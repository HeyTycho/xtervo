// SPDX-License-Identifier: GPL-3.0-only
//! 终端回滚/屏幕快照：可序列化的有界快照 + 空 `Term` 的恢复路径。
//!
//! 设计约束（会话 v3 恢复的第一层，UI/session 尚未接线）：
//! - 快照只含**文本与单元格属性**：字符、前景/背景色（Named/Indexed/Spec 原样
//!   保留）、常用 flags、宽字符语义、零宽组合字符；图片与 OSC 8 超链接位置
//!   **不导出**（图片像素/placement 有独立生命周期，链接位置不适合跨进程持久化）。
//! - 行数有硬上限：[`MAX_SNAPSHOT_HISTORY_LIMIT`]（历史行）和
//!   [`MAX_SNAPSHOT_CELLS`]（历史 + 可见单元格预算）。被丢弃的最旧历史行数
//!   记录在 [`ScrollbackSnapshot::truncated_history`]。
//! - 恢复只接受**全新/空**的 `Term`，且在真实输出之前调用。恢复会：
//!   1. 校验版本/尺寸/空网格（不满足则原样返回错误，不修改 `Term`）；
//!   2. 把滚动区显式复位为全屏（防止旧状态把历史行写进错误的 region）；
//!   3. 用 `scroll_up` 逐屏分配历史行（受 `Term` 自己的 scrollback 上限约束），
//!      只保留快照里最新的可容纳部分；
//!   4. 直接写 grid/cursor，并标记整屏 damage（下一次 `fill_frame` 必须全取）。
//! - 只导出**当前活动 grid**（主屏或备用屏）；备用屏模式本身、滚动区、
//!   光标形状/可见性、SGR 模板与 OSC 调色板不进入快照。恢复后内容是主屏文本，
//!   模式回到 `Term` 默认值。
//! - 恢复按“最新可见屏必须完整保留”处理：`visible` 始终导出全部 screen 行；
//!   `history_limit` 只限制历史行（可见屏本身天然有界）。
//! - 顺序契约：`Term::new` / pane spawn 之后、任何 PTY/transport 字节 feed
//!   之前调用 [`restore_scrollback`]；恢复完成后再把真实输出交给同一个 Term。
//!   违反该顺序会得到 [`RestoreError::TermNotEmpty`]，不会覆盖已有内容。
//!
//! 组合字符/宽字符的损坏数据（例如宽字在最后一列、孤立 spacer、控制字符、
//! 非法颜色索引）在恢复时被跳过或降级为空格，并计入 [`RestoreReport`]，
//! 不会 panic；导出侧重在“真实 grid 的忠实投影”。

use std::fmt;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Grid, GridCell, Row};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{ClearMode, Color, Handler, NamedColor};
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

/// 快照格式版本。字段/语义变化时递增；恢复只接受当前版本。
pub const SNAPSHOT_VERSION: u16 = 1;

/// session 侧默认历史行上限（与默认 scrollback 2000 行一致）。
pub const DEFAULT_SNAPSHOT_HISTORY_LIMIT: usize = 2_000;

/// 单张快照最多导出的历史行数。超过 `history_limit` 的调用会被夹到该值，
/// 并写入 [`ScrollbackSnapshot::history_limit`]。
pub const MAX_SNAPSHOT_HISTORY_LIMIT: usize = 10_000;

/// 单张快照最多包含的单元格数（历史 + 可见）。按 [`CellSnapshot`] 估算，
/// 达到上限时核心数据结构约占 32 MiB（不含 Vec/序列化后的字符串开销）。
pub const MAX_SNAPSHOT_CELLS: usize = 2_000_000;

/// 单个单元格的可序列化快照。
///
/// `flags` 直接保存 alacritty `Flags` 的低 16 位（与 [`crate::frame::flags`]
/// 数值一致）：BOLD / ITALIC / UNDERLINE / INVERSE / WIDE_CHAR /
/// WIDE_CHAR_SPACER / WRAPLINE 等。恢复时用 `Flags::from_bits_truncate`
/// 过滤未知位，因此旧快照不会把新版本内部位写进 grid。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellSnapshot {
    /// 单元格基础字符。`\t` 导出为空格（与 Frame 的渲染语义一致）。
    pub ch: char,
    pub fg: SnapshotColor,
    pub bg: SnapshotColor,
    pub flags: u16,
}

impl Default for CellSnapshot {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: SnapshotColor::named(NamedColor::Foreground as u16),
            bg: SnapshotColor::named(NamedColor::Background as u16),
            flags: 0,
        }
    }
}

/// 颜色的可序列化形式：保留 named/indexed 身份，而不是过早解析成 RGB。
///
/// `Named` 的值是 alacritty 0.26 `NamedColor` 的判别值（0–15 为 ANSI 基础色，
/// 256 起为 Foreground/Background/Cursor/Dim* 等）。格式版本 1 固定该映射；
/// 恢复时遇到未知值会回退到默认前景/背景色并计入
/// [`RestoreReport::skipped_cells`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotColor {
    Named(u16),
    Indexed(u8),
    Spec { r: u8, g: u8, b: u8 },
}

impl SnapshotColor {
    pub const fn named(index: u16) -> Self {
        Self::Named(index)
    }

    pub const fn indexed(index: u8) -> Self {
        Self::Indexed(index)
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::Spec { r, g, b }
    }

    fn from_color(color: Color) -> Self {
        match color {
            Color::Named(named) => Self::Named(named as u16),
            Color::Indexed(index) => Self::Indexed(index),
            Color::Spec(rgb) => Self::Spec {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            },
        }
    }

    /// 恢复成 alacritty 颜色；未知 named 值回退到 `fallback` 并返回 `true`。
    fn resolve_counting(self, fallback: NamedColor) -> (Color, bool) {
        match self {
            Self::Named(index) => match named_color(index) {
                Some(named) => (Color::Named(named), false),
                None => (Color::Named(fallback), true),
            },
            Self::Indexed(index) => (Color::Indexed(index), false),
            Self::Spec { r, g, b } => (
                Color::Spec(alacritty_terminal::vte::ansi::Rgb { r, g, b }),
                false,
            ),
        }
    }
}

fn named_color(index: u16) -> Option<NamedColor> {
    Some(match index {
        0 => NamedColor::Black,
        1 => NamedColor::Red,
        2 => NamedColor::Green,
        3 => NamedColor::Yellow,
        4 => NamedColor::Blue,
        5 => NamedColor::Magenta,
        6 => NamedColor::Cyan,
        7 => NamedColor::White,
        8 => NamedColor::BrightBlack,
        9 => NamedColor::BrightRed,
        10 => NamedColor::BrightGreen,
        11 => NamedColor::BrightYellow,
        12 => NamedColor::BrightBlue,
        13 => NamedColor::BrightMagenta,
        14 => NamedColor::BrightCyan,
        15 => NamedColor::BrightWhite,
        256 => NamedColor::Foreground,
        257 => NamedColor::Background,
        258 => NamedColor::Cursor,
        259 => NamedColor::DimBlack,
        260 => NamedColor::DimRed,
        261 => NamedColor::DimGreen,
        262 => NamedColor::DimYellow,
        263 => NamedColor::DimBlue,
        264 => NamedColor::DimMagenta,
        265 => NamedColor::DimCyan,
        266 => NamedColor::DimWhite,
        267 => NamedColor::BrightForeground,
        268 => NamedColor::DimForeground,
        _ => return None,
    })
}

/// 某个单元格上挂的零宽码位（组合音标、ZWJ、变体选择符）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZeroWidthSnapshot {
    pub col: u16,
    pub chars: Vec<char>,
}

/// 一行单元格快照；`cells` 长度通常等于 `cols`（导出不做尾部裁剪，
/// 保证列对齐和宽字符 spacer 位置稳定）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineSnapshot {
    pub cells: Vec<CellSnapshot>,
    #[serde(default)]
    pub zerowidth: Vec<ZeroWidthSnapshot>,
}

/// 光标在可见屏内的位置（top = 0）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSnapshot {
    pub row: u16,
    pub col: u16,
    /// 光标停在最后一列且下一次输入需要先换行（alacritty
    /// `Cursor::input_needs_wrap`）。
    #[serde(default)]
    pub pending_wrap: bool,
}

/// 有界的终端屏幕 + 回滚历史快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackSnapshot {
    pub version: u16,
    pub cols: u16,
    pub rows: u16,
    /// 本次导出生效的历史行上限（已按 [`MAX_SNAPSHOT_HISTORY_LIMIT`] 和
    /// [`MAX_SNAPSHOT_CELLS`] 夹紧）。
    pub history_limit: usize,
    /// 因上限/预算被丢弃的最旧历史行数。
    pub truncated_history: usize,
    /// 保留的历史行，最旧在前；最后一行紧邻可见屏顶部。
    pub history: Vec<LineSnapshot>,
    /// 可见屏（活动 grid 的底部 screen，不随用户滚动偏移变化），top → bottom；
    /// 导出时长度 = `rows`。
    pub visible: Vec<LineSnapshot>,
    pub cursor: CursorSnapshot,
}

impl ScrollbackSnapshot {
    pub fn total_lines(&self) -> usize {
        self.history.len() + self.visible.len()
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn is_empty(&self) -> bool {
        self.history.is_empty() && self.visible.is_empty()
    }
}

/// 导出快照。不会失败：`history_limit` 会被夹到硬上限，超出部分记录在
/// `truncated_history`。可见屏始终完整导出。
pub fn capture_scrollback<T: EventListener>(
    term: &Term<T>,
    history_limit: usize,
) -> ScrollbackSnapshot {
    let cols = term.columns();
    let rows = term.screen_lines();

    // 预算：可见屏优先，剩余单元格预算才分给历史行。
    let visible_cells = cols.saturating_mul(rows);
    let cell_budget_lines = if cols == 0 {
        0
    } else {
        MAX_SNAPSHOT_CELLS.saturating_sub(visible_cells) / cols
    };
    let effective_limit = history_limit
        .min(MAX_SNAPSHOT_HISTORY_LIMIT)
        .min(cell_budget_lines);
    capture_scrollback_with_limit(term, effective_limit)
}

/// 按调用方给出的会话 cell 预算导出快照。
///
/// 与 [`capture_scrollback`] 一样，可见屏优先、剩余预算分给最新历史行；区别是
/// `max_cells` 按 `Term` **当前实际**的 cols/rows 计算并严格生效（同时仍受
/// [`MAX_SNAPSHOT_CELLS`] 约束）。后台捕获按 UI 收集时的尺寸计划预算，若 pane
/// 在捕获前变宽/变高，actor/core 因此仍能把历史行裁剪到剩余会话预算内。
/// 若当前可见屏本身已超过预算，返回 [`SnapshotError::CellBudgetExceeded`]，
/// 不分配快照。
pub fn capture_scrollback_with_cells<T: EventListener>(
    term: &Term<T>,
    history_limit: usize,
    max_cells: usize,
) -> Result<ScrollbackSnapshot, SnapshotError> {
    let cols = term.columns();
    let rows = term.screen_lines();
    let visible_cells = cols.saturating_mul(rows);
    let budget = max_cells.min(MAX_SNAPSHOT_CELLS);
    if visible_cells > budget {
        return Err(SnapshotError::CellBudgetExceeded {
            limit: budget,
            required: visible_cells,
        });
    }
    let cell_budget_lines = if cols == 0 {
        0
    } else {
        (budget - visible_cells) / cols
    };
    let effective_limit = history_limit
        .min(MAX_SNAPSHOT_HISTORY_LIMIT)
        .min(cell_budget_lines);
    Ok(capture_scrollback_with_limit(term, effective_limit))
}

fn capture_scrollback_with_limit<T: EventListener>(
    term: &Term<T>,
    effective_limit: usize,
) -> ScrollbackSnapshot {
    let cols = term.columns();
    let rows = term.screen_lines();
    let grid = term.grid();
    let history_total = grid.history_size();
    let kept = history_total.min(effective_limit);

    let mut history = Vec::with_capacity(kept);
    for index in 0..kept {
        // 保留最新 kept 行：最旧的一行是 -kept。
        let line = Line(-(kept as i32) + index as i32);
        history.push(capture_line(grid, line, cols));
    }

    let visible = (0..rows)
        .map(|row| capture_line(grid, Line(row as i32), cols))
        .collect();

    let cursor_point = grid.cursor.point;
    let last_cursor_row = rows.saturating_sub(1) as i32;
    let cursor = CursorSnapshot {
        row: cursor_point.line.0.clamp(0, last_cursor_row.max(0)) as u16,
        col: cursor_point.column.0.min(cols.saturating_sub(1)) as u16,
        pending_wrap: grid.cursor.input_needs_wrap,
    };

    ScrollbackSnapshot {
        version: SNAPSHOT_VERSION,
        cols: u16::try_from(cols).unwrap_or(u16::MAX),
        rows: u16::try_from(rows).unwrap_or(u16::MAX),
        history_limit: effective_limit,
        truncated_history: history_total.saturating_sub(kept),
        history,
        visible,
        cursor,
    }
}

fn capture_line(grid: &Grid<Cell>, line: Line, cols: usize) -> LineSnapshot {
    let mut cells = Vec::with_capacity(cols);
    let mut zerowidth = Vec::new();
    for col in 0..cols {
        let cell = &grid[Point::new(line, Column(col))];
        // `\t` 是 alacritty 在 HT 跳过的格子里写的占位符，没有字形；
        // 快照是文本语义，统一成空格。
        let ch = if cell.c == '\t' { ' ' } else { cell.c };
        cells.push(CellSnapshot {
            ch,
            fg: SnapshotColor::from_color(cell.fg),
            bg: SnapshotColor::from_color(cell.bg),
            flags: cell.flags.bits(),
        });
        if let Some(chars) = cell.zerowidth() {
            if !chars.is_empty() {
                zerowidth.push(ZeroWidthSnapshot {
                    col: u16::try_from(col).unwrap_or(u16::MAX),
                    chars: chars.to_vec(),
                });
            }
        }
    }
    LineSnapshot { cells, zerowidth }
}

/// 恢复失败原因。失败时 `Term` 不被修改。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreError {
    UnsupportedVersion(u16),
    DimensionMismatch {
        snapshot_cols: u16,
        snapshot_rows: u16,
        term_cols: usize,
        term_rows: usize,
    },
    /// 目标 `Term` 已经不是全新状态（有内容/历史/光标移动/选区/备用屏）。
    /// 说明调用顺序违反了“restore 必须在真实输出之前”。
    TermNotEmpty,
    /// PaneHandle 侧 actor 不可用/回复超时（纯 `restore_scrollback` 不会返回它）。
    PaneUnavailable,
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "不支持的快照版本 {version}（需要 {SNAPSHOT_VERSION}）")
            }
            Self::DimensionMismatch {
                snapshot_cols,
                snapshot_rows,
                term_cols,
                term_rows,
            } => write!(
                f,
                "快照尺寸 {snapshot_cols}x{snapshot_rows} 与 Term {term_cols}x{term_rows} 不一致"
            ),
            Self::TermNotEmpty => write!(f, "目标 Term 非空：恢复必须在真实输出之前"),
            Self::PaneUnavailable => write!(f, "pane actor 不可用或回复超时"),
        }
    }
}

impl std::error::Error for RestoreError {}

/// 导出侧错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// PaneHandle 侧 actor 已退出/控制队列阻塞/回复超时。
    PaneUnavailable,
    /// 当前可见屏本身已超过请求的 cell 预算，未分配快照。
    CellBudgetExceeded { limit: usize, required: usize },
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PaneUnavailable => write!(f, "pane actor 不可用或回复超时"),
            Self::CellBudgetExceeded { limit, required } => write!(
                f,
                "scrollback 可见屏超出 cell 预算（需要 {required}，上限 {limit}）"
            ),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// 恢复结果/统计：历史行是否被目标 scrollback 上限截断、损坏单元格处理数等。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub history_lines: usize,
    pub visible_lines: usize,
    /// 快照里有、但目标 Term 的 scrollback 上限容纳不下的最旧历史行数。
    pub dropped_history: usize,
    /// 被跳过/降级为空格或默认色的单元格数（宽字不完整、控制字符、
    /// 未知颜色索引等）。
    pub skipped_cells: usize,
    /// 被跳过的零宽字符/挂载点数量。
    pub skipped_zerowidth: usize,
    /// 快照光标越界，恢复时被夹回可见屏。
    pub cursor_clamped: bool,
}

/// 把快照恢复到**空 `Term`**。
///
/// 顺序契约见模块文档：必须在任何输出字节 feed 之前调用。恢复会分配历史行、
/// 覆盖可见屏与光标，并把 grid 标记为整屏 damage；滚动区被复位为全屏。
/// 失败时不做任何修改。恢复后滚动偏移为 0（底部）。
/// 快照不恢复滚动区以外的模式/保存光标/tab stops/调色板覆盖；这些状态属于
/// 应用输出，应该在恢复完成后由真实输出重新建立。
pub fn restore_scrollback<T: EventListener>(
    term: &mut Term<T>,
    snapshot: &ScrollbackSnapshot,
) -> Result<RestoreReport, RestoreError> {
    if snapshot.version != SNAPSHOT_VERSION {
        return Err(RestoreError::UnsupportedVersion(snapshot.version));
    }

    let cols = term.columns();
    let rows = term.screen_lines();
    if snapshot.cols as usize != cols || snapshot.rows as usize != rows {
        return Err(RestoreError::DimensionMismatch {
            snapshot_cols: snapshot.cols,
            snapshot_rows: snapshot.rows,
            term_cols: cols,
            term_rows: rows,
        });
    }

    if !term_is_pristine(term) {
        return Err(RestoreError::TermNotEmpty);
    }

    // 1) 显式复位滚动区为全屏：后续 scroll_up 才会把行推进正确的历史缓冲。
    //    全新 Term 下该调用等价于默认状态，只额外把光标归零。
    Handler::set_scrolling_region(term, 1, None);
    // 2) 空 Term 上清“已保存回滚”是 no-op，但会 mark_fully_damaged：
    //    grid 是直接写入的，不经过 Handler，必须显式让下一次拉帧整屏重取。
    Handler::clear_screen(term, ClearMode::Saved);

    // 3) 分配历史行。每次 scroll_up 最多滚动一屏；目标 Term 的
    //    scrolling_history 上限由 alacritty 在 increase_scroll_limit 里夹紧，
    //    历史不再增长时立即停止（避免对超大快照空转）。
    let requested_history = snapshot.history.len().min(MAX_SNAPSHOT_HISTORY_LIMIT);
    let mut allocated = 0usize;
    while allocated < requested_history {
        let chunk = rows.max(1).min(requested_history - allocated);
        let before = term.history_size();
        Handler::scroll_up(term, chunk);
        let after = term.history_size();
        if after <= before {
            break;
        }
        allocated = after;
    }
    let kept_history = term.history_size().min(snapshot.history.len());
    let mut report = RestoreReport {
        history_lines: kept_history,
        visible_lines: rows,
        dropped_history: snapshot.history.len().saturating_sub(kept_history),
        ..RestoreReport::default()
    };

    let mut scratch: Vec<Cell> = vec![Cell::default(); cols];
    let history_start = snapshot.history.len().saturating_sub(kept_history);
    for index in 0..kept_history {
        let line = Line(-(kept_history as i32) + index as i32);
        let source = &snapshot.history[history_start + index];
        write_line(
            &mut term.grid_mut()[line],
            Some(source),
            cols,
            &mut scratch,
            &mut report,
        );
    }

    for row in 0..rows {
        let source = snapshot.visible.get(row);
        write_line(
            &mut term.grid_mut()[Line(row as i32)],
            source,
            cols,
            &mut scratch,
            &mut report,
        );
    }

    // 4) 光标最后写入：历史分配/滚动都基于旧光标，先写会被后续 scroll_up 改掉。
    let cursor_row = snapshot.cursor.row as usize;
    let cursor_col = snapshot.cursor.col as usize;
    let clamped_row = cursor_row.min(rows.saturating_sub(1));
    let clamped_col = cursor_col.min(cols.saturating_sub(1));
    report.cursor_clamped = cursor_row != clamped_row || cursor_col != clamped_col;
    let grid = term.grid_mut();
    grid.cursor.point = Point::new(Line(clamped_row as i32), Column(clamped_col));
    grid.cursor.input_needs_wrap = snapshot.cursor.pending_wrap && !report.cursor_clamped;
    grid.cursor.template = Cell::default();

    Ok(report)
}

/// 目标 Term 是否“刚创建、还没有任何输出”。
///
/// 除了 grid 内容/历史/光标，还检查备用屏、选区和显示偏移。滚动区没有公开
/// 读取接口，因此恢复时用 `set_scrolling_region(1, None)` 显式复位。
fn term_is_pristine<T: EventListener>(term: &Term<T>) -> bool {
    if term.history_size() != 0
        || term.grid().display_offset() != 0
        || term.selection.is_some()
        || term.mode().contains(TermMode::ALT_SCREEN)
        // 任何非默认模式（bracketed paste/鼠标上报/插入模式/KEYPAD…）都说明
        // 已经有输出被解析过；快照不恢复模式，继续恢复会把状态拼错。
        || *term.mode() != TermMode::default()
    {
        return false;
    }
    // OSC 4/10/11/12 覆盖只存在 Term.colors()；快照不携带，非空即非全新。
    if (0..alacritty_terminal::term::color::COUNT).any(|index| term.colors()[index].is_some()) {
        return false;
    }
    let grid = term.grid();
    let cursor = grid.cursor.point;
    if cursor.line != Line(0) || cursor.column != Column(0) || grid.cursor.input_needs_wrap {
        return false;
    }
    let rows = term.screen_lines();
    let cols = term.columns();
    for row in 0..rows {
        for col in 0..cols {
            if !grid[Point::new(Line(row as i32), Column(col))].is_empty() {
                return false;
            }
        }
    }
    true
}

/// 把一行快照写进 grid 行；缺失/损坏的单元格降级为默认空格并计数。
fn write_line(
    row: &mut Row<Cell>,
    source: Option<&LineSnapshot>,
    cols: usize,
    scratch: &mut Vec<Cell>,
    report: &mut RestoreReport,
) {
    scratch.resize(cols, Cell::default());
    let mut prev_wide_ok = false;

    for col in 0..cols {
        let Some(snapshot_cell) = source.and_then(|line| line.cells.get(col)) else {
            scratch[col] = Cell::default();
            prev_wide_ok = false;
            continue;
        };

        let cell = cell_from_snapshot(snapshot_cell, report);
        let mut flags = cell.flags;

        if flags.contains(Flags::WIDE_CHAR) {
            // 宽字必须占两列：当前字符宽度必须是 2，且右邻必须是 spacer。
            // 导出时不做跨行拼接，所以行尾宽字一律视为损坏。
            flags.remove(Flags::WIDE_CHAR_SPACER);
            let next_is_spacer = col + 1 < cols
                && source
                    .and_then(|line| line.cells.get(col + 1))
                    .is_some_and(|next| {
                        Flags::from_bits_truncate(next.flags).contains(Flags::WIDE_CHAR_SPACER)
                            && !Flags::from_bits_truncate(next.flags).contains(Flags::WIDE_CHAR)
                    });
            let width_ok = cell.c.width() == Some(2);
            if width_ok && next_is_spacer {
                scratch[col] = Cell { flags, ..cell };
                prev_wide_ok = true;
            } else {
                // 宽字降级：占两列的字符无法塞进一个 cell，直接变空格；
                // 宽度本来就不是 2 的字符保留文本、只去掉错误的宽字标记。
                flags.remove(Flags::WIDE_CHAR);
                let repaired = if width_ok {
                    report.skipped_cells += 1;
                    Cell {
                        c: ' ',
                        flags,
                        ..cell
                    }
                } else {
                    report.skipped_cells += 1;
                    Cell { flags, ..cell }
                };
                scratch[col] = repaired;
                prev_wide_ok = false;
            }
        } else if flags.contains(Flags::WIDE_CHAR_SPACER) {
            if prev_wide_ok {
                // spacer 固定是空格；样式（bg/underline 等）跟随快照。
                scratch[col] = Cell {
                    c: ' ',
                    flags,
                    ..cell
                };
            } else {
                flags.remove(Flags::WIDE_CHAR_SPACER);
                report.skipped_cells += 1;
                scratch[col] = Cell {
                    c: ' ',
                    flags,
                    ..cell
                };
            }
            prev_wide_ok = false;
        } else {
            scratch[col] = cell;
            prev_wide_ok = false;
        }
    }

    for col in 0..cols {
        row[Column(col)] = scratch[col].clone();
    }

    // 零宽字符必须在基础字符写完后挂载；孤立 spacer/越界列直接跳过。
    if let Some(source) = source {
        for entry in &source.zerowidth {
            let col = entry.col as usize;
            if col >= cols {
                report.skipped_zerowidth += entry.chars.len().max(1);
                continue;
            }
            if row[Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER) {
                report.skipped_zerowidth += entry.chars.len().max(1);
                continue;
            }
            for &ch in &entry.chars {
                if ch.is_control() {
                    report.skipped_zerowidth += 1;
                } else {
                    row[Column(col)].push_zerowidth(ch);
                }
            }
        }
    }
}

fn cell_from_snapshot(snapshot: &CellSnapshot, report: &mut RestoreReport) -> Cell {
    let (fg, fg_repaired) = snapshot.fg.resolve_counting(NamedColor::Foreground);
    let (bg, bg_repaired) = snapshot.bg.resolve_counting(NamedColor::Background);
    if fg_repaired || bg_repaired {
        report.skipped_cells += 1;
    }
    let ch = if snapshot.ch == '\t' || snapshot.ch.is_control() {
        if snapshot.ch != '\t' {
            report.skipped_cells += 1;
        }
        ' '
    } else {
        snapshot.ch
    };
    Cell {
        c: ch,
        fg,
        bg,
        flags: Flags::from_bits_truncate(snapshot.flags),
        extra: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::vte::ansi::Processor;

    use crate::pane::GridSize;

    fn test_term(cols: usize, rows: usize, scrollback: usize) -> Term<VoidListener> {
        let config = TermConfig {
            scrolling_history: scrollback,
            ..TermConfig::default()
        };
        Term::new(config, &GridSize::new(cols, rows), VoidListener)
    }

    fn feed(term: &mut Term<VoidListener>, bytes: &[u8]) {
        let mut processor: Processor = Processor::new();
        processor.advance(term, bytes);
    }

    fn row_text(term: &Term<VoidListener>, row: i32) -> String {
        let cols = term.columns();
        let mut text: String = (0..cols)
            .map(|col| term.grid()[Point::new(Line(row), Column(col))].c)
            .collect();
        while text.ends_with(' ') {
            text.pop();
        }
        text
    }

    #[test]
    fn named_color_mapping_matches_alacritty_discriminants() {
        // 序列化格式 v1 依赖这些数值；vte/alacritty 调整判别值时测试会先失败。
        let variants = [
            NamedColor::Black,
            NamedColor::Red,
            NamedColor::Green,
            NamedColor::Yellow,
            NamedColor::Blue,
            NamedColor::Magenta,
            NamedColor::Cyan,
            NamedColor::White,
            NamedColor::BrightBlack,
            NamedColor::BrightRed,
            NamedColor::BrightGreen,
            NamedColor::BrightYellow,
            NamedColor::BrightBlue,
            NamedColor::BrightMagenta,
            NamedColor::BrightCyan,
            NamedColor::BrightWhite,
            NamedColor::Foreground,
            NamedColor::Background,
            NamedColor::Cursor,
            NamedColor::DimBlack,
            NamedColor::DimRed,
            NamedColor::DimGreen,
            NamedColor::DimYellow,
            NamedColor::DimBlue,
            NamedColor::DimMagenta,
            NamedColor::DimCyan,
            NamedColor::DimWhite,
            NamedColor::BrightForeground,
            NamedColor::DimForeground,
        ];
        for named in variants {
            assert_eq!(named_color(named as u16), Some(named));
        }
        assert_eq!(named_color(16), None);
        assert_eq!(named_color(65535), None);
    }

    #[test]
    fn cell_snapshot_is_compact_enough_for_memory_bound() {
        // 预算按 2M cells / 32 MiB 估算；结构体超过 16B 会显著抬高实际占用。
        assert!(
            std::mem::size_of::<CellSnapshot>() <= 16,
            "CellSnapshot 变成 {} 字节，需重算 MAX_SNAPSHOT_CELLS",
            std::mem::size_of::<CellSnapshot>()
        );
    }

    #[test]
    fn roundtrip_text_and_styles() {
        let mut source = test_term(40, 3, 20);
        feed(
            &mut source,
            b"\x1b[1;31mBoldRed\x1b[0m \x1b[3;44mItalicBg\x1b[0m \x1b[4mUnder\x1b[0m \x1b[7mInv\x1b[0m\r\n",
        );
        feed(
            &mut source,
            b"\x1b[38;5;208mIdx\x1b[0m \x1b[38;2;1;2;3mSpec\x1b[0m",
        );

        let snapshot = capture_scrollback(&source, 10);
        assert_eq!(snapshot.version, SNAPSHOT_VERSION);
        assert_eq!(snapshot.history.len(), 0);
        assert_eq!(snapshot.visible.len(), 3);
        assert_eq!(row_text(&source, 0), "BoldRed ItalicBg Under Inv");
        assert_eq!(row_text(&source, 1), "Idx Spec");

        let mut target = test_term(40, 3, 20);
        let report = restore_scrollback(&mut target, &snapshot).expect("restore");
        assert_eq!(report.history_lines, 0);
        assert_eq!(report.skipped_cells, 0);
        assert_eq!(row_text(&target, 0), "BoldRed ItalicBg Under Inv");
        assert_eq!(row_text(&target, 1), "Idx Spec");

        // 直接比对原始颜色与 flags，确认 Named/Indexed/Spec 身份未被解析丢失。
        let bold = &target.grid()[Point::new(Line(0), Column(0))];
        assert_eq!(bold.fg, Color::Named(NamedColor::Red));
        assert!(bold.flags.contains(Flags::BOLD));
        let italic = &target.grid()[Point::new(Line(0), Column(8))];
        assert!(italic.flags.contains(Flags::ITALIC));
        assert_eq!(italic.bg, Color::Named(NamedColor::Blue));
        let under = &target.grid()[Point::new(Line(0), Column(17))];
        assert!(under.flags.contains(Flags::UNDERLINE));
        let inverse = &target.grid()[Point::new(Line(0), Column(23))];
        assert!(inverse.flags.contains(Flags::INVERSE));
        let indexed = &target.grid()[Point::new(Line(1), Column(0))];
        assert_eq!(indexed.fg, Color::Indexed(208));
        let spec = &target.grid()[Point::new(Line(1), Column(4))];
        assert_eq!(
            spec.fg,
            Color::Spec(alacritty_terminal::vte::ansi::Rgb { r: 1, g: 2, b: 3 })
        );

        // 再导出应完全一致（包括光标与空行）。
        assert_eq!(capture_scrollback(&target, 10), snapshot);
    }

    #[test]
    fn wide_chars_and_zerwowidth_roundtrip() {
        let mut source = test_term(20, 2, 10);
        feed(&mut source, "中文A e\u{0301}".as_bytes());
        let snapshot = capture_scrollback(&source, 10);

        let mut target = test_term(20, 2, 10);
        let report = restore_scrollback(&mut target, &snapshot).expect("restore");
        assert_eq!(report.skipped_cells, 0);
        assert_eq!(report.skipped_zerowidth, 0);

        let first = &target.grid()[Point::new(Line(0), Column(0))];
        assert_eq!(first.c, '中');
        assert!(first.flags.contains(Flags::WIDE_CHAR));
        let spacer = &target.grid()[Point::new(Line(0), Column(1))];
        assert_eq!(spacer.c, ' ');
        assert!(spacer.flags.contains(Flags::WIDE_CHAR_SPACER));
        let second = &target.grid()[Point::new(Line(0), Column(2))];
        assert_eq!(second.c, '文');
        assert!(second.flags.contains(Flags::WIDE_CHAR));
        // 组合重音挂在 e 上，而不是单独占列。
        let accented = &target.grid()[Point::new(Line(0), Column(6))];
        assert_eq!(accented.c, 'e');
        assert_eq!(accented.zerowidth(), Some(&['\u{0301}'][..]));
        assert_eq!(capture_scrollback(&target, 10), snapshot);
    }

    #[test]
    fn hard_wrapped_line_keeps_wrapline_flag() {
        // 10 列：正好写满后自动折行，WRAPLINE 在最后一格上。
        let mut source = test_term(10, 3, 10);
        feed(&mut source, b"0123456789AB");
        assert!(source.grid()[Point::new(Line(0), Column(9))]
            .flags
            .contains(Flags::WRAPLINE));
        let snapshot = capture_scrollback(&source, 10);
        let mut target = test_term(10, 3, 10);
        restore_scrollback(&mut target, &snapshot).expect("restore");
        assert!(target.grid()[Point::new(Line(0), Column(9))]
            .flags
            .contains(Flags::WRAPLINE));
        assert_eq!(row_text(&target, 0), "0123456789");
        assert_eq!(row_text(&target, 1), "AB");
    }

    #[test]
    fn history_truncation_is_bounded_and_metadata_explicit() {
        // 6 行视口 + 10 行历史；limit=4 只保留最新 4 行历史。
        let mut source = test_term(30, 6, 10);
        for i in 0..16 {
            feed(&mut source, format!("L{i}\r\n").as_bytes());
        }
        let history_size = source.history_size();
        assert!(history_size >= 10, "history_size={history_size}");

        let snapshot = capture_scrollback(&source, 4);
        assert_eq!(snapshot.history_limit, 4);
        assert_eq!(snapshot.history.len(), 4);
        assert_eq!(snapshot.truncated_history, history_size - 4);
        // 可见屏始终完整。
        assert_eq!(snapshot.visible.len(), 6);

        // 目标 scrollback 更小：只保留最新 2 行历史，并显式报告丢弃数。
        let mut small = test_term(30, 6, 2);
        let report = restore_scrollback(&mut small, &snapshot).expect("restore");
        assert_eq!(report.history_lines, 2);
        assert_eq!(report.dropped_history, 2);
        assert_eq!(small.history_size(), 2);
        // 保留的是快照里最新的历史行（L9/L10），不是最旧的。
        assert_eq!(row_text(&small, -2), "L9");
        assert_eq!(row_text(&small, -1), "L10");
        assert_eq!(row_text(&small, 0), "L11");

        // 超大 limit 被硬上限夹紧。
        let clamped = capture_scrollback(&source, usize::MAX);
        assert!(clamped.history_limit <= MAX_SNAPSHOT_HISTORY_LIMIT);
        assert_eq!(clamped.truncated_history, 0);
        assert_eq!(clamped.history.len(), history_size);
    }

    #[test]
    fn capture_with_cells_caps_history_against_actual_widened_dimensions() {
        // 计划时是 4x2，实际捕获前 pane 变宽到 10x2：历史行上限必须按
        // Term 当前实际尺寸重算，而不是沿用 UI 侧旧尺寸的 history_limit。
        let mut source = test_term(4, 2, 64);
        for i in 0..20 {
            feed(&mut source, format!("L{i}\r\n").as_bytes());
        }
        source.resize(GridSize::new(10, 2));
        assert_eq!(source.columns(), 10);
        assert_eq!(source.screen_lines(), 2);
        assert!(source.history_size() >= 2);

        // 可见屏 10*2=20 cells；预算 40 只允许再保留 2 行历史。
        let bounded = capture_scrollback_with_cells(&source, 10, 40).expect("within budget");
        assert_eq!((bounded.cols, bounded.rows), (10, 2));
        assert_eq!(bounded.history_limit, 2);
        assert_eq!(bounded.history.len(), 2);
        assert_eq!(bounded.visible.len(), 2);
        let cells = (bounded.history.len() + bounded.visible.len()) * bounded.cols as usize;
        assert!(cells <= 40, "captured cells {cells} exceeded budget 40");

        // 预算连实际可见屏（20 cells）都放不下：拒绝导出，不分配超预算快照。
        assert_eq!(
            capture_scrollback_with_cells(&source, 10, 19).unwrap_err(),
            SnapshotError::CellBudgetExceeded {
                limit: 19,
                required: 20
            }
        );

        // 旧 API 保持兼容：仍按 core 硬上限导出完整可见屏与请求范围内的历史。
        let legacy = capture_scrollback(&source, 10);
        assert_eq!((legacy.cols, legacy.rows), (10, 2));
        assert_eq!(legacy.history.len(), 10);
        assert_eq!(legacy.visible.len(), 2);
    }

    #[test]
    fn zero_limit_and_empty_term_roundtrip() {
        let mut source = test_term(10, 3, 10);
        let empty = capture_scrollback(&source, 0);
        assert!(empty.history.is_empty());
        assert_eq!(empty.history_limit, 0);
        assert_eq!(empty.truncated_history, 0);
        assert_eq!(empty.visible.len(), 3);
        assert_eq!(empty.visible[0].cells.len(), 10);

        // 零上限时历史被全部丢弃，但可见屏仍可恢复。
        for i in 0..8 {
            feed(&mut source, format!("X{i}\r\n").as_bytes());
        }
        let no_history = capture_scrollback(&source, 0);
        assert!(no_history.history.is_empty());
        assert_eq!(no_history.truncated_history, source.history_size());
        assert_eq!(no_history.visible.len(), 3);

        let mut target = test_term(10, 3, 10);
        let report = restore_scrollback(&mut target, &no_history).expect("restore");
        assert_eq!(report.history_lines, 0);
        assert_eq!(target.history_size(), 0);
        assert_eq!(capture_scrollback(&target, 10).visible, no_history.visible);

        // 空快照（0 行可见）也是合法数据：不能 panic，尺寸匹配时清空屏幕。
        let zero = ScrollbackSnapshot {
            version: SNAPSHOT_VERSION,
            cols: 10,
            rows: 3,
            history_limit: 0,
            truncated_history: 0,
            history: Vec::new(),
            visible: Vec::new(),
            cursor: CursorSnapshot {
                row: 0,
                col: 0,
                pending_wrap: false,
            },
        };
        let mut target2 = test_term(10, 3, 10);
        let report = restore_scrollback(&mut target2, &zero).expect("zero snapshot");
        assert_eq!(report.visible_lines, 3);
        assert_eq!(row_text(&target2, 0), "");
        assert!(target2.grid().cursor.point == Point::new(Line(0), Column(0)));
    }

    #[test]
    fn restore_then_feed_new_output_continues_at_cursor() {
        let mut source = test_term(20, 4, 20);
        feed(&mut source, b"old line\r\nprompt> ");
        let snapshot = capture_scrollback(&source, 20);
        assert_eq!(row_text(&source, 1), "prompt>");
        assert_eq!(source.grid().cursor.point.column, Column(8));

        let mut target = test_term(20, 4, 20);
        restore_scrollback(&mut target, &snapshot).expect("restore");
        // 恢复后 damage 必须是整屏，增量 pull 才不会漏画。
        assert!(matches!(
            target.damage(),
            alacritty_terminal::term::TermDamage::Full
        ));

        feed(&mut target, b"new");
        assert_eq!(row_text(&target, 0), "old line");
        assert_eq!(row_text(&target, 1), "prompt> new");
        assert_eq!(target.grid().cursor.point.column, Column(11));

        // 继续输出触发滚动：历史增长且视口仍正确。
        feed(&mut target, b"\r\nnext\r\nnext2\r\nnext3");
        assert!(target.history_size() >= 1);
        assert!(row_text(&target, 3).starts_with("next"));
    }

    #[test]
    fn damaged_and_partial_snapshots_do_not_panic() {
        let mut source = test_term(8, 2, 10);
        feed(&mut source, b"ab\r\ncd");
        let mut broken = capture_scrollback(&source, 10);

        // 行内单元格数不足/超出、控制字符、非法颜色索引、坏 flags。
        broken.history_limit = usize::MAX;
        broken.history = vec![LineSnapshot {
            cells: vec![
                CellSnapshot {
                    ch: '\u{0007}',
                    fg: SnapshotColor::Named(9999),
                    bg: SnapshotColor::Indexed(255),
                    flags: Flags::BOLD.bits(),
                },
                CellSnapshot {
                    ch: '界',
                    fg: SnapshotColor::named(NamedColor::Foreground as u16),
                    bg: SnapshotColor::named(NamedColor::Background as u16),
                    // 最后一列宽字：没有 spacer，必须降级。
                    flags: Flags::WIDE_CHAR.bits() | 0x8000,
                },
            ],
            zerowidth: vec![
                ZeroWidthSnapshot {
                    col: 0,
                    chars: vec!['\u{0001}', '\u{0301}'],
                },
                ZeroWidthSnapshot {
                    col: 99,
                    chars: vec!['x'],
                },
                ZeroWidthSnapshot {
                    col: 1,
                    chars: vec!['y'],
                },
            ],
        }];
        // 可见行故意只给半行/空行。
        broken.visible = vec![LineSnapshot {
            cells: vec![CellSnapshot::default()],
            zerowidth: Vec::new(),
        }];
        broken.cursor = CursorSnapshot {
            row: 99,
            col: 99,
            pending_wrap: true,
        };

        let mut target = test_term(8, 2, 10);
        let report = restore_scrollback(&mut target, &broken).expect("damaged snapshot");
        assert!(report.skipped_cells > 0);
        assert!(report.skipped_zerowidth > 0);
        assert!(report.cursor_clamped);
        assert_eq!(target.grid().cursor.point, Point::new(Line(1), Column(7)));
        // 损坏宽字没有留下越界/spacer 不一致（损坏行在历史里）。
        let last = &target.grid()[Point::new(Line(-1), Column(1))];
        assert!(!last.flags.contains(Flags::WIDE_CHAR));
        assert_eq!(last.c, ' ');

        // 非法版本/尺寸/非空 Term：返回错误且不修改内容。
        let mut not_empty = test_term(8, 2, 10);
        feed(&mut not_empty, b"keep");
        let before = capture_scrollback(&not_empty, 10);
        let error = restore_scrollback(&mut not_empty, &capture_scrollback(&source, 10))
            .expect_err("must reject non-empty term");
        assert_eq!(error, RestoreError::TermNotEmpty);
        assert_eq!(capture_scrollback(&not_empty, 10).visible, before.visible);

        let mut mismatched = test_term(9, 2, 10);
        assert!(matches!(
            restore_scrollback(&mut mismatched, &broken),
            Err(RestoreError::DimensionMismatch { .. })
        ));
        let old_version = ScrollbackSnapshot {
            version: 0,
            ..broken
        };
        let mut fresh = test_term(8, 2, 10);
        assert_eq!(
            restore_scrollback(&mut fresh, &old_version).unwrap_err(),
            RestoreError::UnsupportedVersion(0)
        );
    }

    #[test]
    fn snapshot_is_serde_roundtrippable() {
        fn assert_serde<T>()
        where
            T: Serialize + for<'de> Deserialize<'de>,
        {
        }
        assert_serde::<ScrollbackSnapshot>();
        assert_serde::<CellSnapshot>();
        assert_serde::<SnapshotColor>();

        let mut source = test_term(12, 2, 10);
        feed(&mut source, b"\x1b[31mhi\x1b[0m");
        let snapshot = capture_scrollback(&source, 10);
        let json = serde_json::to_string(&snapshot).expect("serialize");
        let decoded: ScrollbackSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, snapshot);
        let mut target = test_term(12, 2, 10);
        restore_scrollback(&mut target, &decoded).expect("restore decoded");
        assert_eq!(capture_scrollback(&target, 10), snapshot);
    }
}
