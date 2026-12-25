// SPDX-License-Identifier: GPL-3.0-only
//! 会话快照：把窗口几何 / tabs / 分屏树 / 每个 pane 的工作目录存盘，重启后原样拉起。
//!
//! 当前落盘格式是 **v3 多窗口**（[`SnapshotV2`]）：布局与 v2 相同，每个 leaf
//! 可选带一份有界屏幕/滚动历史（[`ScrollbackBlob`]，默认关闭）。v1 单窗口文件
//! （[`Snapshot`]）和 v2 文件仍可读：v1 加载时包装成单窗口，v2 的
//! `scrollback=None`，都会按 v3 内存模型处理。
//!
//! 默认只存**布局与 cwd**；只有 opt-in `restore_scrollback` 时才写屏幕/历史。
//! 运行中的进程与凭据永远不写入快照。
//!
//! 纯数据 + 纯函数，不碰 Slint，便于单测；落盘用「临时文件 + fsync + rename」
//! 保证原子性，半截文件永远不会被当成有效快照读进来（版本号也会兜底），
//! 并保留上一代 `.bak` 供损坏/未知版本时回退。

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use xtervo_core::ScrollbackSnapshot;

use crate::workspace::{Dir, Node, PaneId};

/// 当前落盘格式版本：v3 多窗口 + 可选 per-leaf scrollback。
///
/// v3 相对 v2 只增加 [`Tree::Leaf::scrollback`]（`None` 时不写键），布局结构与
/// v2 完全相同；v2 文件仍可读，读入后按 v3 内存模型处理（`scrollback=None`）。
pub const VERSION: u32 = 3;

/// 仍可读取的上一代格式：v2 多窗口（无 scrollback）。写盘一律写 [`VERSION`]。
pub const PREVIOUS_VERSION: u32 = 2;

/// 旧版（v1）单窗口格式版本，只用于读取兼容。
///
/// v1 没有像素窗口几何；迁移时单窗口的 `geometry` 为
/// [`WindowGeometry::UNKNOWN`]。v1 的 `cols/rows` 是字符网格，多窗口格式没有
/// 对应字段，因此旧 [`load`] 适配层返回 0（恢复端回退默认窗口尺寸）。
pub const LEGACY_VERSION: u32 = 1;

/// v1 单窗口迁移到多窗口格式时使用的窗口 id。
///
/// 与 WindowRegistry 的首个窗口一致（`WindowId` 从 1 开始单调递增）。
pub const LEGACY_WINDOW_ID: u64 = 1;

// ---------------------------------------------------------------- 滚动历史 codec

/// session v3 leaf `scrollback.codec` 的当前编码：base64(gzip(JSON(snapshot)))。
pub const SCROLLBACK_CODEC: &str = "gzip+base64";

/// 压缩后（gzip 字节）单 leaf 上限；超过则丢弃该 leaf 历史，不影响布局。
pub const MAX_SCROLLBACK_COMPRESSED_BYTES: usize = 512 * 1024;

/// 解压后（JSON 字节）单 leaf 上限。
pub const MAX_SCROLLBACK_DECOMPRESSED_BYTES: usize = 8 * 1024 * 1024;

/// 一次恢复会话允许解压的总字节数（所有 leaf 合计）；超出后剩余 leaf 历史丢弃。
pub const MAX_SCROLLBACK_DECOMPRESSED_BYTES_PER_SESSION: usize = 32 * 1024 * 1024;

/// 一次写盘允许的 scrollback 单元格总数（约 16 MiB 解压前）。
pub const MAX_SCROLLBACK_CELLS_PER_SESSION: usize = 1_000_000;

/// 单个 session.json / `.bak` 文件（也就是外层 JSON）的硬上限。
///
/// 必须在 `fs::read` 分配整份文件之前用 metadata/有界读取拒绝超大文件；
/// 布局 + 正常预算内的 scrollback 远小于该值。
pub const MAX_SESSION_FILE_BYTES: usize = 32 * 1024 * 1024;

/// 默认每 pane 恢复多少行历史；设置项范围 0..=2000。
pub const DEFAULT_RESTORE_SCROLLBACK_LINES: usize = 500;

/// 设置项允许的最大历史行数。
pub const MAX_RESTORE_SCROLLBACK_LINES: usize = 2000;

/// 把配置/手写文件里的行数夹到 0..=2000。
pub fn clamp_restore_scrollback_lines(lines: usize) -> usize {
    lines.min(MAX_RESTORE_SCROLLBACK_LINES)
}

fn default_scrollback_codec() -> String {
    SCROLLBACK_CODEC.to_string()
}

/// 单个 leaf 的滚动历史 blob；v3 additive 字段，`None` 时不写出。
///
/// `data` 是 `base64(gzip(JSON(ScrollbackSnapshot)))`。恢复时先校验压缩/解压
/// 上限与 `cols/rows`，再交给 core 的空 `Term` 恢复；任何一步失败都只丢这个
/// leaf 的历史。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackBlob {
    /// 编码标识；缺省按 [`SCROLLBACK_CODEC`]（向前兼容手写/旧数据）。
    #[serde(default = "default_scrollback_codec")]
    pub codec: String,
    /// 导出时 Term 的字符网格尺寸；恢复端 Term 不同则放弃该 leaf 历史。
    pub cols: u16,
    pub rows: u16,
    /// 写盘裁剪后是否丢弃过最旧历史（仅信息/诊断用）。
    #[serde(default)]
    pub truncated_history: bool,
    /// base64(gzip(JSON(ScrollbackSnapshot))).
    pub data: String,
}

/// codec 失败原因：全部是“丢弃该 leaf 历史”的可恢复错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrollbackCodecError {
    UnsupportedCodec(String),
    TooLarge {
        stage: &'static str,
        limit: usize,
        actual: usize,
    },
    SessionBudgetExceeded {
        limit: usize,
        requested: usize,
    },
    Corrupt(String),
    Io(String),
}

impl std::fmt::Display for ScrollbackCodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedCodec(codec) => write!(f, "不支持的 scrollback codec: {codec}"),
            Self::TooLarge {
                stage,
                limit,
                actual,
            } => write!(f, "scrollback {stage} 超限: {actual}B > {limit}B"),
            Self::SessionBudgetExceeded { limit, requested } => write!(
                f,
                "scrollback 会话预算不足: 需要 {requested}，剩余上限 {limit}"
            ),
            Self::Corrupt(reason) => write!(f, "scrollback 数据损坏: {reason}"),
            Self::Io(reason) => write!(f, "scrollback 编解码 IO 失败: {reason}"),
        }
    }
}

impl std::error::Error for ScrollbackCodecError {}

/// 写盘时的跨 pane 单元格预算；每个 leaf 先保证可见屏、再按剩余预算保留历史。
#[derive(Clone, Debug)]
pub struct ScrollbackEncodeBudget {
    remaining_cells: usize,
    /// 本次预算的初始上限；`consumed()` 以它为基准，便于按会话预算初始化。
    limit_cells: usize,
}

impl Default for ScrollbackEncodeBudget {
    fn default() -> Self {
        Self {
            remaining_cells: MAX_SCROLLBACK_CELLS_PER_SESSION,
            limit_cells: MAX_SCROLLBACK_CELLS_PER_SESSION,
        }
    }
}

impl ScrollbackEncodeBudget {
    pub fn new() -> Self {
        Self::default()
    }

    /// 用指定的完整会话 cell 上限构造预算（初始 `consumed() == 0`）。
    ///
    /// 捕获调度按实际会话预算初始化，保证编码扣账与导出预留账本使用同一上限。
    pub fn with_limit_cells(limit_cells: usize) -> Self {
        Self {
            remaining_cells: limit_cells,
            limit_cells,
        }
    }

    pub fn remaining_cells(&self) -> usize {
        self.remaining_cells
    }

    /// 已计入的单元格数（可见屏 + 保留的历史；诊断用）。
    pub fn consumed(&self) -> usize {
        self.limit_cells.saturating_sub(self.remaining_cells)
    }
}

/// 恢复时的跨 leaf 解压预算；超出后只丢弃后续历史，不拒绝布局。
#[derive(Clone, Debug)]
pub struct ScrollbackDecodeBudget {
    remaining_bytes: usize,
}

impl Default for ScrollbackDecodeBudget {
    fn default() -> Self {
        Self {
            remaining_bytes: MAX_SCROLLBACK_DECOMPRESSED_BYTES_PER_SESSION,
        }
    }
}

impl ScrollbackDecodeBudget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remaining_bytes(&self) -> usize {
        self.remaining_bytes
    }

    /// 从已消耗后的剩余额度恢复预算（SessionService 跨窗口共享用）。
    pub fn from_remaining_bytes(remaining_bytes: usize) -> Self {
        Self { remaining_bytes }
    }

    fn consume(&mut self, bytes: usize) -> Result<(), ScrollbackCodecError> {
        if bytes > self.remaining_bytes {
            return Err(ScrollbackCodecError::SessionBudgetExceeded {
                limit: self.remaining_bytes,
                requested: bytes,
            });
        }
        self.remaining_bytes -= bytes;
        Ok(())
    }

    /// 记入已经实际解出的字节数；失败路径（损坏 gzip/超限探测）也必须扣账，
    /// 避免后续 leaf 反复复用同一份 32 MiB 解压余额。只扣到 0，不让余额回绕。
    fn charge_consumed(&mut self, bytes: usize) {
        self.remaining_bytes = self.remaining_bytes.saturating_sub(bytes);
    }
}

impl ScrollbackBlob {
    /// 序列化 + gzip + base64。会按 leaf 压缩/解压上限和会话单元格预算裁剪
    /// **最旧的历史行**；可见屏始终保留（单 leaf 仍受 8 MiB 解压上限约束）。
    pub fn encode(
        snapshot: &ScrollbackSnapshot,
        budget: &mut ScrollbackEncodeBudget,
    ) -> Result<Self, ScrollbackCodecError> {
        if snapshot.cols == 0 || snapshot.rows == 0 {
            return Err(ScrollbackCodecError::Corrupt("snapshot 尺寸为 0".into()));
        }
        let cols = snapshot.cols as usize;
        let visible_cells = snapshot.visible.len().saturating_mul(cols);
        // 会话总预算耗尽（连可见屏都放不下）时明确拒绝，绝不置零后继续写后续 pane。
        if budget.remaining_cells == 0 || visible_cells > budget.remaining_cells {
            return Err(ScrollbackCodecError::SessionBudgetExceeded {
                limit: budget.remaining_cells,
                requested: visible_cells.max(1),
            });
        }
        // 可见屏永远保留；历史行只能用剩余单元格预算。预算不足时不写历史。
        let allowed_history = (budget.remaining_cells - visible_cells) / cols;
        let mut keep = snapshot.history.len().min(allowed_history);
        let mut trimmed = snapshot.history.len().saturating_sub(keep);

        let compressed = loop {
            let mut candidate = snapshot.clone();
            // history 是“最旧 → 最新”顺序：超出预算时丢最旧前缀，保留最新后缀。
            if keep < candidate.history.len() {
                candidate.history.drain(..candidate.history.len() - keep);
            }
            candidate.truncated_history = snapshot.truncated_history.saturating_add(trimmed);
            let json = serde_json::to_vec(&candidate)
                .map_err(|error| ScrollbackCodecError::Corrupt(error.to_string()))?;
            if json.len() > MAX_SCROLLBACK_DECOMPRESSED_BYTES {
                if keep == 0 {
                    return Err(ScrollbackCodecError::TooLarge {
                        stage: "解压后",
                        limit: MAX_SCROLLBACK_DECOMPRESSED_BYTES,
                        actual: json.len(),
                    });
                }
                let next = keep / 2;
                trimmed += keep - next;
                keep = next;
                continue;
            }
            let compressed = gzip(&json)?;
            if compressed.len() > MAX_SCROLLBACK_COMPRESSED_BYTES {
                if keep == 0 {
                    return Err(ScrollbackCodecError::TooLarge {
                        stage: "压缩后",
                        limit: MAX_SCROLLBACK_COMPRESSED_BYTES,
                        actual: compressed.len(),
                    });
                }
                let next = keep / 2;
                trimmed += keep - next;
                keep = next;
                continue;
            }
            break compressed;
        };
        let consumed = visible_cells.saturating_add(keep.saturating_mul(cols));
        debug_assert!(consumed <= budget.remaining_cells);
        budget.remaining_cells = budget.remaining_cells.saturating_sub(consumed);
        Ok(Self {
            codec: SCROLLBACK_CODEC.to_string(),
            cols: snapshot.cols,
            rows: snapshot.rows,
            truncated_history: snapshot.truncated_history.saturating_add(trimmed) > 0,
            data: base64::engine::general_purpose::STANDARD.encode(&compressed),
        })
    }

    /// 解码并消耗会话解压预算。失败时调用方丢弃该 leaf 的历史。
    pub fn decode(
        &self,
        budget: &mut ScrollbackDecodeBudget,
    ) -> Result<ScrollbackSnapshot, ScrollbackCodecError> {
        if self.codec != SCROLLBACK_CODEC {
            return Err(ScrollbackCodecError::UnsupportedCodec(self.codec.clone()));
        }
        // 先按 base64 长度上限拒绝，避免为超大数据分配解码缓冲。
        let max_encoded = MAX_SCROLLBACK_COMPRESSED_BYTES
            .div_ceil(3)
            .saturating_mul(4);
        if self.data.len() > max_encoded {
            return Err(ScrollbackCodecError::TooLarge {
                stage: "base64",
                limit: max_encoded,
                actual: self.data.len(),
            });
        }
        let compressed = base64::engine::general_purpose::STANDARD
            .decode(self.data.as_bytes())
            .map_err(|error| ScrollbackCodecError::Corrupt(format!("base64: {error}")))?;
        if compressed.len() > MAX_SCROLLBACK_COMPRESSED_BYTES {
            return Err(ScrollbackCodecError::TooLarge {
                stage: "压缩后",
                limit: MAX_SCROLLBACK_COMPRESSED_BYTES,
                actual: compressed.len(),
            });
        }
        // 先看会话余额，再决定解压上限：余额为 0 时连 gzip 都不启动；
        // 余额不足 8 MiB 时最多读到余额本身，绝不先解压 8 MiB+1 再扣账。
        let remaining = budget.remaining_bytes();
        if remaining == 0 {
            return Err(ScrollbackCodecError::SessionBudgetExceeded {
                limit: 0,
                requested: 1,
            });
        }
        let stream_limit = MAX_SCROLLBACK_DECOMPRESSED_BYTES.min(remaining);
        let mut decoder = GzDecoder::new(compressed.as_slice());
        let mut json = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        let mut reached_eof = false;
        while json.len() < stream_limit {
            let want = (stream_limit - json.len()).min(buf.len());
            let n = match decoder.read(&mut buf[..want]) {
                Ok(0) => {
                    reached_eof = true;
                    break;
                }
                Ok(n) => n,
                Err(error) => {
                    // 已解出的字节同样计入整次恢复的工作上限（失败也不能白解）。
                    budget.charge_consumed(json.len());
                    return Err(ScrollbackCodecError::Corrupt(format!("gzip: {error}")));
                }
            };
            json.extend_from_slice(&buf[..n]);
        }
        if !reached_eof {
            // 只探测 1 字节判断是否超过上限，不把超限数据扩进 json。
            let mut probe = [0u8; 1];
            let n = match decoder.read(&mut probe) {
                Ok(n) => n,
                Err(error) => {
                    budget.charge_consumed(json.len());
                    return Err(ScrollbackCodecError::Corrupt(format!("gzip: {error}")));
                }
            };
            if n > 0 {
                let produced = json.len().saturating_add(n);
                // 超限/余额不足同样已实际解出这些字节：先扣账（截到 0）再报错，
                // 后续 leaf 不能重复使用同一份余额。
                budget.charge_consumed(produced);
                if stream_limit == MAX_SCROLLBACK_DECOMPRESSED_BYTES {
                    return Err(ScrollbackCodecError::TooLarge {
                        stage: "解压后",
                        limit: MAX_SCROLLBACK_DECOMPRESSED_BYTES,
                        actual: produced,
                    });
                }
                return Err(ScrollbackCodecError::SessionBudgetExceeded {
                    limit: remaining,
                    requested: produced,
                });
            }
        }
        budget.consume(json.len())?;
        let snapshot: ScrollbackSnapshot = serde_json::from_slice(&json)
            .map_err(|error| ScrollbackCodecError::Corrupt(format!("json: {error}")))?;
        if snapshot.cols != self.cols || snapshot.rows != self.rows {
            return Err(ScrollbackCodecError::Corrupt(format!(
                "尺寸标记不一致: blob={}x{} snapshot={}x{}",
                self.cols, self.rows, snapshot.cols, snapshot.rows
            )));
        }
        Ok(snapshot)
    }
}

/// 解码一个 Tab 的所有 leaf 历史，按前序返回。
///
/// - `enabled=false`（默认 opt-in 关闭）：完全不读 blob，返回全 None；
/// - 单 leaf 损坏/超限：只丢该 leaf，记日志，布局继续；
/// - `budget` 由一次会话恢复的所有 Tab/窗口共享，超预算后的 leaf 历史丢弃。
pub fn decode_leaf_scrollbacks(
    tree: &Tree,
    enabled: bool,
    budget: &mut ScrollbackDecodeBudget,
) -> Vec<Option<ScrollbackSnapshot>> {
    let blobs = tree.leaf_scrollbacks();
    if !enabled {
        let present = blobs.iter().filter(|blob| blob.is_some()).count();
        if present > 0 {
            eprintln!(
                "[session] 快照含 {present} 个 pane 历史，但 restore_scrollback=false，跳过（隐私开关）"
            );
        }
        return vec![None; blobs.len()];
    }
    blobs
        .into_iter()
        .map(|blob| {
            let blob = blob?;
            match blob.decode(budget) {
                Ok(snapshot) => {
                    eprintln!(
                        "[session] 解码 scrollback: history={} visible={} truncated={}",
                        snapshot.history.len(),
                        snapshot.visible.len(),
                        blob.truncated_history
                    );
                    Some(snapshot)
                }
                Err(error) => {
                    eprintln!("[session] scrollback 丢弃（解码失败，布局继续）: {error}");
                    None
                }
            }
        })
        .collect()
}

fn gzip(json: &[u8]) -> Result<Vec<u8>, ScrollbackCodecError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(json)
        .map_err(|error| ScrollbackCodecError::Io(error.to_string()))?;
    encoder
        .finish()
        .map_err(|error| ScrollbackCodecError::Io(error.to_string()))
}

/// 旧版（v1）单窗口快照。
///
/// 磁盘上的 v1 文件仍可读：加载时由 [`SnapshotV2`] 包装成单窗口 v3。新代码
/// 应直接使用 [`SnapshotV2`]；本类型只作为现有调用方（未接入 WindowRegistry
/// 的 main）的兼容 DTO。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// v1 格式版本。仅内存兼容字段；写盘时由 [`SnapshotV2`] 统一写
    /// [`VERSION`]，恢复时旧适配层填 [`LEGACY_VERSION`]。
    pub version: u32,
    /// v1 的字符网格（v2 用像素几何，不再保存该字段）。
    pub cols: u16,
    pub rows: u16,
    pub active: usize,
    pub tabs: Vec<TabSnapshot>,
}

/// 窗口几何。
///
/// `w/h/x/y` 均为**物理像素**（与窗口系统/`Window::size()` 一致）；pane 布局
/// 使用 Slint 逻辑像素，因此恢复时用同一份 `scale_factor` 把物理宽高换算成
/// 逻辑宽高（`logical_size()`），避免 2× HiDPI 下按物理像素算出的网格翻倍
/// 导致历史 preload 尺寸不匹配。`scale_factor` 是 additive 字段，旧 v2/v3
/// 快照没有该键时按 1.0（历史上 X11 1× 几何）处理。
///
/// `w == 0 || h == 0` 表示未知：v1 迁移还没有像素坐标，恢复端应回退平台
/// 默认尺寸，等窗口打开后的下一次 autosave 再写入真实几何。
///
/// `position_known == false` 表示只有尺寸可信：Wayland 客户端不能读写全局
/// 位置，必须写 false，避免把 (0,0) 污染共享 session 后下次 X11 恢复到左上角。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// 旧版本没有该字段；历史快照都来自 X11，缺省按位置有效处理。
    #[serde(default = "default_position_known")]
    pub position_known: bool,
    /// 保存/恢复正常换算用的 DPI 缩放因子（物理像素 / 逻辑像素）。
    /// 默认 1.0 且不写出，保持旧快照 JSON 形状。
    #[serde(
        default = "default_scale_factor",
        skip_serializing_if = "is_default_scale_factor"
    )]
    pub scale_factor: f32,
}

fn default_position_known() -> bool {
    true
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            position_known: false,
            scale_factor: 1.0,
        }
    }
}

fn default_scale_factor() -> f32 {
    1.0
}

fn is_default_scale_factor(scale: &f32) -> bool {
    *scale == 1.0
}

impl WindowGeometry {
    /// 未知几何（v1 迁移使用）。
    pub const UNKNOWN: Self = Self {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        position_known: false,
        scale_factor: 1.0,
    };

    /// 是否有可用的像素尺寸。
    pub fn is_known(self) -> bool {
        self.w > 0 && self.h > 0
    }

    /// 物理宽高换算成 Slint 逻辑宽高（pane 布局/网格计算单位）。
    ///
    /// 旧快照缺 `scale_factor` 时为 1.0，行为与旧版一致；非法值（<=0/NaN）
    /// 也回退 1.0，避免恢复出 0 尺寸或 NaN 布局。
    pub fn logical_size(self) -> Option<(f32, f32)> {
        if !self.is_known() {
            return None;
        }
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        Some((
            (self.w as f32 / scale).max(1.0),
            (self.h as f32 / scale).max(1.0),
        ))
    }
}

/// 单窗口快照。只含布局：不存进程、scrollback、凭据。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    /// WindowRegistry 分配，进程内单调递增且不复用。
    pub id: u64,
    pub geometry: WindowGeometry,
    pub maximized: bool,
    /// 活跃 Tab 在 `tabs` 中的下标；恢复端必须 clamp 到有效范围。
    pub active_tab: usize,
    pub tabs: Vec<TabSnapshot>,
}

/// 一次恢复最多创建多少个窗口。
///
/// 快照是用户可编辑的纯文本文件；限制窗口数避免损坏/恶意文件让启动阶段
/// 无限创建原生窗口。超出的窗口在恢复时跳过并记日志，不影响前 16 个。
pub const MAX_RESTORE_WINDOWS: usize = 16;

impl WindowSnapshot {
    /// 是否有可恢复的 Tab。空窗口（例如刚创建、还没建 Tab 就崩溃）不参与
    /// 布局恢复：恢复一个空窗口不如让用户从主窗口继续。
    pub fn is_restorable(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// 活跃 Tab 下标 clamp 到有效范围；空窗口返回 0。
    pub fn clamped_active_tab(&self) -> usize {
        if self.tabs.is_empty() {
            0
        } else {
            self.active_tab.min(self.tabs.len() - 1)
        }
    }

    /// 恢复用副本：clamp active_tab，布局字段原样保留。
    pub fn normalized_for_restore(&self) -> Self {
        let mut window = self.clone();
        window.active_tab = window.clamped_active_tab();
        window
    }
}

/// 多窗口快照（结构名 [`SnapshotV2`] 保留；实际写盘版本由 [`VERSION`] 决定）。
///
/// 窗口在写盘和读入时都按 [`WindowSnapshot::id`] 升序稳定排序。重复的窗口
/// id 视为损坏快照：保存拒绝，读取返回 `None`（有 `.bak` 时回退上一代）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotV2 {
    pub version: u32,
    pub windows: Vec<WindowSnapshot>,
}

impl Default for SnapshotV2 {
    fn default() -> Self {
        Self {
            version: VERSION,
            windows: Vec::new(),
        }
    }
}

impl SnapshotV2 {
    /// 构造当前版本快照，并把窗口按 id 稳定排序（窗口顺序与 HashMap 遍历顺序解耦）。
    pub fn new(mut windows: Vec<WindowSnapshot>) -> Self {
        windows.sort_by_key(|window| window.id);
        Self {
            version: VERSION,
            windows,
        }
    }

    /// 稳定按 [`WindowSnapshot::id`] 升序排列。
    pub fn sort_windows(&mut self) {
        self.windows.sort_by_key(|window| window.id);
    }

    /// 去掉所有 leaf 滚动历史的布局投影。
    ///
    /// `last_snapshot` 去重与后台 scrollback 快照/布局 autosave 的先后判断都
    /// 只比较布局；这样后台保存含 scrollback 的 v3 快照后，下一拍 2s 布局
    /// autosave 不会因为“含/不含 scrollback”不同而误判并覆盖掉历史。
    pub fn layout_only(&self) -> Self {
        let mut layout = self.clone();
        for window in &mut layout.windows {
            for tab in &mut window.tabs {
                tab.tree.clear_scrollbacks();
            }
        }
        layout
    }

    /// 兼容旧单窗口调用方：仅当恰好一个窗口时转换为 v1 DTO。
    ///
    /// 多窗口返回 `None`，避免旧启动路径只恢复第一个窗口后调用 [`clear`]，
    /// 把其余窗口从磁盘上删掉。v1 的 `cols/rows` 在多窗口格式没有对应字段，故为 0。
    #[allow(dead_code)] // 启动路径已改读多窗口快照；兼容旧调用方/测试保留
    pub fn to_legacy_single_window(&self) -> Option<Snapshot> {
        if self.windows.len() != 1 {
            return None;
        }
        let window = &self.windows[0];
        Some(Snapshot {
            version: LEGACY_VERSION,
            cols: 0,
            rows: 0,
            active: window.active_tab,
            tabs: window.tabs.clone(),
        })
    }

    /// 恢复计划：按窗口 id 排序、跳过空窗口、clamp active_tab、限制窗口数。
    ///
    /// 部分窗口损坏（空 tabs / 下标越界）只跳过该窗口或修正下标，不返回错误：
    /// 启动路径必须总能拿到一个可用布局。真正的 pane 创建失败由 UI 层逐 Tab
    /// 跳过并回退新 Tab。
    pub fn restorable_windows(&self) -> Vec<WindowSnapshot> {
        let mut windows: Vec<WindowSnapshot> = self
            .windows
            .iter()
            .filter(|window| window.is_restorable())
            .map(WindowSnapshot::normalized_for_restore)
            .collect();
        windows.sort_by_key(|window| window.id);
        if windows.len() > MAX_RESTORE_WINDOWS {
            eprintln!(
                "[session] 快照含 {} 个窗口，超过恢复上限 {MAX_RESTORE_WINDOWS}，忽略其余窗口",
                windows.len()
            );
            windows.truncate(MAX_RESTORE_WINDOWS);
        }
        windows
    }
}

impl Snapshot {
    /// 旧单窗口 DTO → 多窗口快照。
    ///
    /// v1 没有像素几何，迁移窗口的 `geometry` 为 [`WindowGeometry::UNKNOWN`]；
    /// 恢复端应使用平台默认尺寸，随后由 autosave 写入真实几何。
    pub fn to_v2(&self) -> SnapshotV2 {
        SnapshotV2::new(vec![WindowSnapshot {
            id: LEGACY_WINDOW_ID,
            geometry: WindowGeometry::UNKNOWN,
            maximized: false,
            active_tab: self.active,
            tabs: self.tabs.clone(),
        }])
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub title: String,
    /// 聚焦 pane 在叶子**前序**中的下标（与 [`Node::panes`] 同序）。
    pub focused: usize,
    /// Tab 是否 Pin 在标签栏左侧固定区。additive：旧快照没有该键时视为 false，
    /// false 也不写出，保持旧快照体积/格式。
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// 用户手动改过标题；恢复后继续阻止 OSC 标题覆盖。additive。
    #[serde(default, skip_serializing_if = "is_false")]
    pub title_locked: bool,
    pub tree: Tree,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Leaf `scrollback` 的容错反序列化：先收成 raw JSON value，再单独解析 blob。
///
/// 损坏/缺字段/类型不对的 `scrollback` 只丢弃该 leaf 历史并打印警告；
/// 外层窗口/标签/布局仍正常加载。顶层版本号校验仍在 `parse_snapshot_bytes`
/// 里处理未知/未来版本（照旧拒绝并回退 `.bak`）。
fn deserialize_leaf_scrollback<'de, D>(deserializer: D) -> Result<Option<ScrollbackBlob>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    match serde_json::from_value::<ScrollbackBlob>(raw) {
        Ok(blob) => Ok(Some(blob)),
        Err(error) => {
            eprintln!(
                "[session] 忽略损坏的 leaf scrollback（仅丢弃该 pane 历史，布局继续）: {error}"
            );
            Ok(None)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Tree {
    Leaf {
        cwd: Option<String>,
        /// 该 pane 打开时使用的 Profile ID（可选；旧快照/手动新 Tab 为 None）。
        /// 只存关联，不存凭据/连接状态；恢复失败时调用方回退普通 shell。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<u64>,
        /// session v3：退出/手动保存时导出的屏幕 + 有界滚动历史。
        ///
        /// 默认关闭（`restore_scrollback=false`）时始终为 None 且不写出键，
        /// 保持 v2 体积；v2 文件读入同样得到 None。
        ///
        /// 反序列化在 JSON 边界容错：单个 leaf 的 `scrollback` 缺字段/类型错误
        /// 只丢该 leaf 的历史并记警告，不让整份布局解析失败或回退 `.bak`。
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_leaf_scrollback"
        )]
        scrollback: Option<ScrollbackBlob>,
    },
    Split {
        dir: SplitDir,
        ratio: f32,
        a: Box<Tree>,
        b: Box<Tree>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    Row,
    Col,
}

impl From<Dir> for SplitDir {
    fn from(dir: Dir) -> Self {
        match dir {
            Dir::Row => Self::Row,
            Dir::Col => Self::Col,
        }
    }
}

impl From<SplitDir> for Dir {
    fn from(dir: SplitDir) -> Self {
        match dir {
            SplitDir::Row => Dir::Row,
            SplitDir::Col => Dir::Col,
        }
    }
}

impl Tree {
    /// 应用层布局树 → 快照树（顺带记录每个叶子的 cwd）。
    ///
    /// 兼容旧调用：不记录 Profile 关联。需要恢复连接类型时用
    /// [`Tree::from_node_with_profiles`]。
    #[allow(dead_code)]
    pub fn from_node(node: &Node, cwds: &HashMap<PaneId, Option<String>>) -> Tree {
        Self::from_node_with_profiles(node, cwds, &HashMap::new())
    }

    /// 同时记录每个叶子的 Profile ID（`None` = 普通 shell / 无关联）。
    pub fn from_node_with_profiles(
        node: &Node,
        cwds: &HashMap<PaneId, Option<String>>,
        profiles: &HashMap<PaneId, Option<u64>>,
    ) -> Tree {
        match node {
            Node::Leaf(id) => Tree::Leaf {
                cwd: cwds.get(id).cloned().flatten(),
                profile_id: profiles.get(id).copied().flatten(),
                scrollback: None,
            },
            Node::Split { dir, ratio, a, b } => Tree::Split {
                dir: (*dir).into(),
                ratio: *ratio,
                a: Box::new(Tree::from_node_with_profiles(a, cwds, profiles)),
                b: Box::new(Tree::from_node_with_profiles(b, cwds, profiles)),
            },
        }
    }

    /// 叶子 cwd，前序排列（与 [`Node::panes`] 一致，恢复时用来对位）。
    pub fn leaf_cwds(&self) -> Vec<Option<String>> {
        let mut out = Vec::new();
        self.collect_cwds(&mut out);
        out
    }

    /// 叶子 Profile ID，前序排列（与 [`Tree::leaf_cwds`] 一一对应）。
    pub fn leaf_profiles(&self) -> Vec<Option<u64>> {
        let mut out = Vec::new();
        self.collect_profiles(&mut out);
        out
    }

    fn collect_cwds(&self, out: &mut Vec<Option<String>>) {
        match self {
            Tree::Leaf { cwd, .. } => out.push(cwd.clone()),
            Tree::Split { a, b, .. } => {
                a.collect_cwds(out);
                b.collect_cwds(out);
            }
        }
    }

    fn collect_profiles(&self, out: &mut Vec<Option<u64>>) {
        match self {
            Tree::Leaf { profile_id, .. } => out.push(*profile_id),
            Tree::Split { a, b, .. } => {
                a.collect_profiles(out);
                b.collect_profiles(out);
            }
        }
    }

    /// 清空所有叶子的滚动历史（只保留布局/cwd/profile）。
    pub fn clear_scrollbacks(&mut self) {
        match self {
            Tree::Leaf { scrollback, .. } => *scrollback = None,
            Tree::Split { a, b, .. } => {
                a.clear_scrollbacks();
                b.clear_scrollbacks();
            }
        }
    }

    /// 叶子滚动历史，前序排列（与 [`Tree::leaf_cwds`] 一一对应）。
    pub fn leaf_scrollbacks(&self) -> Vec<Option<ScrollbackBlob>> {
        let mut out = Vec::new();
        self.collect_scrollbacks(&mut out);
        out
    }

    fn collect_scrollbacks(&self, out: &mut Vec<Option<ScrollbackBlob>>) {
        match self {
            Tree::Leaf { scrollback, .. } => out.push(scrollback.clone()),
            Tree::Split { a, b, .. } => {
                a.collect_scrollbacks(out);
                b.collect_scrollbacks(out);
            }
        }
    }

    /// 按前序把滚动历史绑到叶子上；数量不符返回 false（布局保持不变）。
    ///
    /// 布局树本身不新增并行数组：scrollback 直接挂在 leaf 上，因此 leaf 顺序
    /// 与 cwd/profile 的遍历顺序一致，不会因列表重排而错位。
    pub fn attach_scrollbacks(&mut self, scrollbacks: &[Option<ScrollbackBlob>]) -> bool {
        if scrollbacks.len() != self.leaf_count() {
            return false;
        }
        let mut cursor = 0;
        self.attach_scrollbacks_at(scrollbacks, &mut cursor);
        true
    }

    fn attach_scrollbacks_at(
        &mut self,
        scrollbacks: &[Option<ScrollbackBlob>],
        cursor: &mut usize,
    ) {
        match self {
            Tree::Leaf { scrollback, .. } => {
                *scrollback = scrollbacks.get(*cursor).cloned().flatten();
                *cursor += 1;
            }
            Tree::Split { a, b, .. } => {
                a.attach_scrollbacks_at(scrollbacks, cursor);
                b.attach_scrollbacks_at(scrollbacks, cursor);
            }
        }
    }

    pub fn leaf_count(&self) -> usize {
        match self {
            Tree::Leaf { .. } => 1,
            Tree::Split { a, b, .. } => a.leaf_count() + b.leaf_count(),
        }
    }

    /// 把叶子按前序绑定到给定 id；数量不符返回 None（拒绝恢复半张树）。
    pub fn assign(&self, ids: &[PaneId]) -> Option<Node> {
        if ids.len() != self.leaf_count() {
            return None;
        }
        let mut cursor = 0;
        self.build(ids, &mut cursor)
    }

    fn build(&self, ids: &[PaneId], cursor: &mut usize) -> Option<Node> {
        match self {
            Tree::Leaf { .. } => {
                let id = *ids.get(*cursor)?;
                *cursor += 1;
                Some(Node::Leaf(id))
            }
            Tree::Split { dir, ratio, a, b } => Some(Node::Split {
                dir: (*dir).into(),
                ratio: *ratio,
                a: Box::new(a.build(ids, cursor)?),
                b: Box::new(b.build(ids, cursor)?),
            }),
        }
    }
}

/// 会话恢复能做什么、不能做什么（SESS-006）。
///
/// “恢复会话”恢复的是**布局 + cwd + 本地 Profile 的启动配置**；重启后每个 pane
/// 都是新的 shell 进程，不恢复运行中的进程，也不自动连 SSH/Serial/Telnet。
/// 屏幕/滚动历史默认不恢复；只有显式开启 `restore_scrollback`（opt-in，
/// 明文写 session 文件）时，才恢复正常退出时保存的有界文本快照。
/// UI 用它生成明确标注，避免把“布局恢复”误解成“进程续跑”。
pub struct RestoreBoundaries {
    /// 会恢复的内容（面向用户的一句话）。
    pub restored: [&'static str; 3],
    /// 不会恢复的内容；进程/历史/远端连接各一条。
    pub not_restored: [&'static str; 3],
}

/// 中英文恢复边界说明；默认保持“远端不自动建连”的旧口径。
pub fn restore_boundaries(zh: bool) -> RestoreBoundaries {
    restore_boundaries_with(zh, false)
}

/// 按 `restore_connect_profiles` 开关生成恢复边界说明。
///
/// 开启时说明远端 Profile 会在满足 known_hosts/非交互认证条件时重连，否则仍
/// 回退普通 shell；关闭时文案与旧版逐字一致。
pub fn restore_boundaries_with(zh: bool, reconnect_remote_profiles: bool) -> RestoreBoundaries {
    if reconnect_remote_profiles {
        if zh {
            return RestoreBoundaries {
                restored: [
                    "分屏布局与比例",
                    "每个 pane 的工作目录",
                    "本地 Profile 的启动配置（shell/参数/env/外观）及满足安全条件的 SSH/Serial/Telnet 重连",
                ],
                not_restored: [
                    "运行中的进程：重启后是新的 shell",
                    "滚动历史与屏幕内容（默认不恢复；需显式开启「恢复滚动历史」）",
                    "未满足 known_hosts/非交互认证条件的 SSH 连接：回退普通 shell",
                ],
            };
        }
        return RestoreBoundaries {
            restored: [
                "Split layout and ratios",
                "Working directory of each pane",
                "Local profile launch settings (shell/args/env/appearance) and safe SSH/Serial/Telnet reconnects",
            ],
            not_restored: [
                "Running processes: a restart starts a new shell",
                "Scrollback and screen contents (off by default; requires the opt-in restore setting)",
                "SSH connections without a verified known_hosts entry or non-interactive auth: fall back to a plain shell",
            ],
        };
    }
    if zh {
        RestoreBoundaries {
            restored: [
                "分屏布局与比例",
                "每个 pane 的工作目录",
                "本地 Profile 的启动配置（shell/参数/env/外观）",
            ],
            not_restored: [
                "运行中的进程：重启后是新的 shell",
                "滚动历史与屏幕内容（默认不恢复；需显式开启「恢复滚动历史」）",
                "SSH/Serial/Telnet 连接：不自动建连",
            ],
        }
    } else {
        RestoreBoundaries {
            restored: [
                "Split layout and ratios",
                "Working directory of each pane",
                "Local profile launch settings (shell/args/env/appearance)",
            ],
            not_restored: [
                "Running processes: a restart starts a new shell",
                "Scrollback and screen contents (off by default; requires the opt-in restore setting)",
                "SSH/Serial/Telnet connections: never auto-connect",
            ],
        }
    }
}

/// 单行完整说明（设置页/日志共用）：`布局+cwd+Profile；不恢复 …`。
pub fn restore_boundaries_text(zh: bool) -> String {
    restore_boundaries_text_with(zh, false)
}

/// 按是否允许恢复时重连远端 Profile 生成单行恢复边界说明。
pub fn restore_boundaries_text_with(zh: bool, reconnect_remote_profiles: bool) -> String {
    let b = restore_boundaries_with(zh, reconnect_remote_profiles);
    if zh {
        format!(
            "恢复：{}。不恢复：{}。",
            b.restored.join("、"),
            b.not_restored.join("；")
        )
    } else {
        format!(
            "Restored: {}. Not restored: {}.",
            b.restored.join(", "),
            b.not_restored.join("; ")
        )
    }
}

/// 快照文件路径：`XTERVO_SESSION` 优先（测试/多实例用），否则 XDG 状态目录。
pub fn snapshot_path() -> PathBuf {
    if let Some(p) = std::env::var_os("XTERVO_SESSION") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("xtervo").join("session.json")
}

/// 保存旧单窗口 DTO：兼容包装，实际写当前版本（单窗口 v3）。
///
/// 这样未接入 WindowRegistry 的调用方不用改签名，也不会再写出 v1。
pub fn save(snap: &Snapshot) -> io::Result<PathBuf> {
    let path = snapshot_path();
    save_to(&path, snap)?;
    Ok(path)
}

/// 读取 v1/v2/v3 快照并适配成旧单窗口 DTO。
///
/// 多窗口 v2 返回 `None`（见 [`SnapshotV2::to_legacy_single_window`]），避免
/// 旧启动路径 `clear()` 掉其它窗口；文件保持不动。
pub fn load() -> Option<Snapshot> {
    load_from(&snapshot_path())
}

/// 只读 v1 文件的字符网格，用于迁移启动尺寸。
///
/// v2/未知版本/坏文件返回 `None`；不会像 [`load`] 那样对多窗口 v2 打
/// “旧 API 不恢复”日志（启动探测阶段没有必要）。
pub fn legacy_grid() -> Option<(u16, u16)> {
    let bytes = read_capped_file(&snapshot_path(), MAX_SESSION_FILE_BYTES).ok()?;
    let probe: VersionProbe = serde_json::from_slice(&bytes).ok()?;
    if probe.version != LEGACY_VERSION {
        return None;
    }
    let legacy: Snapshot = serde_json::from_slice(&bytes).ok()?;
    Some((legacy.cols, legacy.rows))
}

/// 消费掉快照：恢复成功后调用，避免下次手动 `--restore` 又拉一遍旧布局。
pub fn clear() {
    let path = snapshot_path();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(backup_path(&path));
    let _ = std::fs::remove_file(tmp_path(&path));
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

fn tmp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

/// 创建/截断仅所有者可读写的文件（Unix 0600），不依赖进程 umask。
///
/// v3 session 可能含明文终端文本（token/密码）；临时文件、主文件（由临时文件
/// rename 而来）和 `.bak` 都必须从创建时就只有 0600。已存在的残留临时文件
/// 也显式收紧权限，避免旧版留下的 0664 被 rename 成主文件。
fn create_private_file(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        std::fs::File::create(path)
    }
}

/// 把 src 复制到新的仅所有者可读写目标文件（不继承源文件较宽的权限）。
///
/// 备份轮转也必须受 [`MAX_SESSION_FILE_BYTES`] 硬上限约束：先用打开后的
/// metadata 拒绝超大文件（不创建临时文件/不复制），再用有界读取防止检查后
/// 文件继续增长导致无界 I/O/临时空间。
fn copy_private_file(src: &Path, dst: &Path, limit: usize) -> io::Result<u64> {
    let mut input = std::fs::File::open(src)?;
    let metadata = input.metadata()?;
    let len = metadata.len();
    if len > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("备份源文件大小 {len}B 超过上限 {limit}B"),
        ));
    }
    let mut output = create_private_file(dst)?;
    let mut limited = (&mut input).take(limit as u64 + 1);
    let copied = io::copy(&mut limited, &mut output)?;
    if copied > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("备份复制大小 {copied}B 超过上限 {limit}B"),
        ));
    }
    Ok(copied)
}

fn unique_window_ids(windows: &[WindowSnapshot]) -> bool {
    let mut ids: Vec<u64> = windows.iter().map(|window| window.id).collect();
    ids.sort_unstable();
    ids.windows(2).all(|pair| pair[0] != pair[1])
}

/// 保存多窗口快照（当前 v3，主路径）。
#[allow(dead_code)] // WindowRegistry 接入后由 main 使用；当前由单测覆盖
pub fn save_v2(snap: &SnapshotV2) -> io::Result<PathBuf> {
    let path = snapshot_path();
    save_v2_to(&path, snap)?;
    Ok(path)
}

/// 读取多窗口快照（v2/v3）；v1 文件会自动迁移成单窗口 v3。函数名沿用 `load_v2`。
#[allow(dead_code)] // WindowRegistry 接入后由 main 使用；当前由单测覆盖
pub fn load_v2() -> Option<SnapshotV2> {
    load_v2_from(&snapshot_path())
}

/// 旧 API 的路径版包装：单窗口 DTO 转成当前版本后原子落盘。
pub fn save_to(path: &Path, snap: &Snapshot) -> io::Result<()> {
    save_v2_to(path, &snap.to_v2())
}

/// 给底层 I/O 错误补充路径上下文，同时保留原始 `ErrorKind`（测试/调用方按
/// PermissionDenied / NoSpaceLeft 等分类处理）。
fn with_path_context(error: io::Error, context: impl AsRef<str>) -> io::Error {
    let kind = error.kind();
    io::Error::new(kind, format!("{}: {error}", context.as_ref()))
}

/// 原子写当前版本(v3)：临时文件 + fsync，rename 前把当前文件复制为上一代 `.bak`，
/// 最后 fsync 父目录。保存前校验版本与窗口 id 唯一性，拒绝写坏快照。
///
/// 进程内串行化同路径写盘（固定 `.tmp` 名不能并发写）；写临时文件中途失败会
/// 删除半截文件，已有主快照与 `.bak` 保持原样。失败只返回带路径上下文的
/// `io::Error`，不 panic。
pub fn save_v2_to(path: &Path, snap: &SnapshotV2) -> io::Result<()> {
    // 覆盖所有 app 写盘路径（布局 autosave、后台 scrollback、退出/重启、测试）；
    // poison 只说明之前某次写盘线程 panic，仍继续用锁内数据避免二次崩溃。
    static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _save_guard = SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if snap.version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unsupported session snapshot version {} (expected {VERSION})",
                snap.version
            ),
        ));
    }
    if !unique_window_ids(&snap.windows) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "duplicate window id in session snapshot",
        ));
    }
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|error| {
                with_path_context(error, format!("创建 session 目录 {} 失败", dir.display()))
            })?;
        }
    }
    // 窗口顺序稳定 sorted by WindowId，不受 HashMap 遍历顺序影响。
    let mut ordered = snap.clone();
    ordered.sort_windows();
    let json = serde_json::to_vec_pretty(&ordered).map_err(io::Error::other)?;
    if json.len() > MAX_SESSION_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "session snapshot {}B exceeds limit {}B",
                json.len(),
                MAX_SESSION_FILE_BYTES
            ),
        ));
    }

    let tmp = tmp_path(path);
    let write_tmp = (|| -> io::Result<()> {
        let mut file = create_private_file(&tmp).map_err(|error| {
            with_path_context(error, format!("创建临时快照 {} 失败", tmp.display()))
        })?;
        file.write_all(&json).map_err(|error| {
            with_path_context(error, format!("写入临时快照 {} 失败", tmp.display()))
        })?;
        file.sync_all().map_err(|error| {
            with_path_context(error, format!("同步临时快照 {} 失败", tmp.display()))
        })?;
        Ok(())
    })();
    if let Err(error) = write_tmp {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    // 保留上一代。先把主文件复制到唯一的同目录临时文件，再对**复制出来的字节**
    // 做解析校验；只有解析和 fsync 都成功才原子替换 .bak。这样既避免检查/复制
    // 之间的竞态，也不会在备份 fsync 失败时用可能未落盘的文件替换好备份。
    if path.is_file() {
        static BACKUP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let backup = backup_path(path);
        let seq = BACKUP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let backup_tmp = backup.with_file_name(format!(
            ".{}.{}.{seq}.tmp",
            backup.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        let copied = copy_private_file(path, &backup_tmp, MAX_SESSION_FILE_BYTES).is_ok();
        let valid = copied && parse_snapshot(&backup_tmp).is_some();
        if valid {
            let synced = std::fs::File::open(&backup_tmp)
                .and_then(|file| file.sync_all())
                .is_ok();
            if synced {
                if std::fs::rename(&backup_tmp, &backup).is_err() {
                    let _ = std::fs::remove_file(&backup_tmp);
                }
            } else {
                let _ = std::fs::remove_file(&backup_tmp);
            }
        } else {
            let _ = std::fs::remove_file(&backup_tmp);
        }
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(with_path_context(
            error,
            format!("替换 session 快照 {} 失败", path.display()),
        ));
    }
    sync_parent(path);
    Ok(())
}

#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

/// 先看 metadata 上限，再做有界读取；避免超大/被替换的文件先整份进内存。
fn read_capped_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let len = metadata.len();
    if len > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("文件大小 {len}B 超过上限 {limit}B"),
        ));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    let mut limited = file.take(limit as u64 + 1);
    limited.read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("读取大小 {}B 超过上限 {limit}B", bytes.len()),
        ));
    }
    Ok(bytes)
}

fn parse_snapshot(path: &Path) -> Option<SnapshotV2> {
    let bytes = match read_capped_file(path, MAX_SESSION_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("[session] 拒绝读取 {}: {error}", path.display());
            }
            return None;
        }
    };
    parse_snapshot_bytes(&bytes)
}

fn parse_snapshot_bytes(bytes: &[u8]) -> Option<SnapshotV2> {
    if bytes.len() > MAX_SESSION_FILE_BYTES {
        eprintln!(
            "[session] 快照 JSON {}B 超过上限 {}B，拒绝解析",
            bytes.len(),
            MAX_SESSION_FILE_BYTES
        );
        return None;
    }
    let probe: VersionProbe = serde_json::from_slice(bytes).ok()?;
    match probe.version {
        // 旧单窗口文件：结构校验交给 Snapshot，再包装成单窗口 v3。
        LEGACY_VERSION => {
            let legacy: Snapshot = serde_json::from_slice(bytes).ok()?;
            eprintln!("[session] v1 单窗口快照已迁移为 v3 内存模型");
            Some(legacy.to_v2())
        }
        PREVIOUS_VERSION | VERSION => {
            let mut snap: SnapshotV2 = serde_json::from_slice(bytes).ok()?;
            // v2 没有 scrollback 字段：serde default -> None；内存统一按 v3 模型。
            snap.version = VERSION;
            if !unique_window_ids(&snap.windows) {
                return None;
            }
            snap.sort_windows();
            Some(snap)
        }
        // 未知版本（旧版不认识的新格式 / 手改坏版本）一律当损坏。
        _ => None,
    }
}

/// 读取 v1（迁移为单窗口 v3）或 v2/v3；主文件损坏/版本不符时回退上一代 `.bak`。
pub fn load_v2_from(path: &Path) -> Option<SnapshotV2> {
    parse_snapshot(path).or_else(|| {
        // A torn/corrupt primary must not make the user lose the session when a
        // valid previous generation exists.
        let backup = backup_path(path);
        let recovered = parse_snapshot(&backup);
        if recovered.is_some() {
            eprintln!("[session] 主快照损坏/版本不符，已回退 {}", backup.display());
        }
        recovered
    })
}

/// 旧 API 的路径版包装：v1/v2/v3 → 单窗口 DTO；多窗口返回 `None`。
pub fn load_from(path: &Path) -> Option<Snapshot> {
    legacy_from_v2(load_v2_from(path)?)
}

fn legacy_from_v2(snap: SnapshotV2) -> Option<Snapshot> {
    let legacy = snap.to_legacy_single_window();
    if legacy.is_none() && !snap.windows.is_empty() {
        eprintln!(
            "[session] v2 快照含 {} 个窗口；旧单窗口 API 不恢复（保留文件）",
            snap.windows.len()
        );
    }
    legacy
}

fn running_path(path: &Path) -> PathBuf {
    path.with_extension("running")
}

/// Write an unclean-shutdown marker before the UI starts. It is removed only by
/// a normal exit; a crash/kill leaves it behind for the next launch.
pub fn mark_running() -> io::Result<()> {
    mark_running_at(&snapshot_path())
}

fn mark_running_at(path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let marker = running_path(path);
    let mut file = std::fs::File::create(&marker)?;
    writeln!(file, "pid={} started={}", std::process::id(), now_secs())?;
    file.sync_all()?;
    Ok(())
}

pub fn mark_clean() {
    let _ = std::fs::remove_file(running_path(&snapshot_path()));
}

/// True only when a previous process left the running marker behind.
pub fn was_unclean() -> bool {
    was_unclean_at(&snapshot_path())
}

fn was_unclean_at(path: &Path) -> bool {
    running_path(path).is_file()
}

/// 崩溃连击计数的落盘位置（与 running marker 同目录）。
fn crash_streak_path(path: &Path) -> PathBuf {
    path.with_extension("crashes")
}

/// 连续异常退出次数：启动时若检测到上次 unclean 就 +1，正常退出清零。
///
/// 这是 safe mode 的前置数据：连续 N 次崩溃应当降级启动（禁插件/GPU/WASM），
/// 但降级策略本身还没实现，这里只负责把事实记准、并在 UI 里提示。
pub fn bump_crash_streak() -> u8 {
    bump_crash_streak_at(&snapshot_path())
}

fn bump_crash_streak_at(path: &Path) -> u8 {
    let file = crash_streak_path(path);
    // 文件格式：`<次数> <unix 秒>`；只有第一个字段是语义值，旧格式（纯数字）兼容。
    let (previous, bumped_at) = std::fs::read_to_string(&file)
        .ok()
        .map(|text| {
            let mut parts = text.split_whitespace();
            let count = parts.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
            let at = parts
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            (count, at)
        })
        .unwrap_or((0, 0));
    let now = now_secs();
    // 后端回退会 exec 自身（同 pid、静态量失效），10 秒内视为同一次启动，不再累加。
    if bumped_at != 0 && now.saturating_sub(bumped_at) <= 10 {
        return previous;
    }
    let next = previous.saturating_add(1);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut out) = std::fs::File::create(&file) {
        let _ = writeln!(out, "{next} {now}");
        let _ = out.sync_all();
    }
    next
}

/// 读当前连击数（0 = 没有记录）。
pub fn crash_streak() -> u8 {
    crash_streak_at(&snapshot_path())
}

fn crash_streak_at(path: &Path) -> u8 {
    // 文件可能是 `<次数> <unix 秒>`（新）或纯数字（旧），都只取第一个字段。
    std::fs::read_to_string(crash_streak_path(path))
        .ok()
        .and_then(|text| {
            text.split_whitespace()
                .next()
                .and_then(|first| first.parse::<u8>().ok())
        })
        .unwrap_or(0)
}

/// 正常退出清除连击。
pub fn reset_crash_streak() {
    let _ = std::fs::remove_file(crash_streak_path(&snapshot_path()));
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 进程的当前工作目录（`/proc/<pid>/cwd`）。进程已退出时返回 None。
pub fn cwd_of(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwds(pairs: &[(PaneId, Option<&str>)]) -> HashMap<PaneId, Option<String>> {
        pairs
            .iter()
            .map(|(id, c)| (*id, c.map(str::to_string)))
            .collect()
    }

    fn leaf(cwd: Option<&str>, profile_id: Option<u64>) -> Tree {
        Tree::Leaf {
            cwd: cwd.map(str::to_string),
            profile_id,
            scrollback: None,
        }
    }

    fn tab(title: &str, focused: usize, pinned: bool, tree: Tree) -> TabSnapshot {
        TabSnapshot {
            title: title.to_string(),
            focused,
            pinned,
            title_locked: false,
            tree,
        }
    }

    fn geometry(x: i32, y: i32, w: u32, h: u32) -> WindowGeometry {
        WindowGeometry {
            x,
            y,
            w,
            h,
            position_known: true,
            scale_factor: 1.0,
        }
    }

    #[test]
    fn legacy_geometry_without_position_flag_is_position_known() {
        // 旧版本 session 没有 position_known 字段；历史数据来自 X11，必须保留位置。
        let parsed: WindowGeometry = toml::from_str("x = 10\ny = 20\nw = 800\nh = 600\n").unwrap();
        assert!(parsed.position_known);
        assert_eq!(parsed, geometry(10, 20, 800, 600));
    }

    #[test]
    fn tab_title_lock_is_additive_and_defaults_false() {
        let leaf = Tree::Leaf {
            cwd: None,
            profile_id: None,
            scrollback: None,
        };
        let mut t = tab("x", 0, false, leaf.clone());
        assert!(!t.title_locked);
        let plain = toml::to_string(&t).unwrap();
        assert!(
            !plain.contains("title_locked"),
            "false 不写出，保持旧格式: {plain}"
        );

        t.title_locked = true;
        let locked = toml::to_string(&t).unwrap();
        assert!(locked.contains("title_locked = true"), "{locked}");
        let back: TabSnapshot = toml::from_str(&locked).unwrap();
        assert!(back.title_locked);
        assert_eq!(back.title, "x");
    }

    #[test]
    fn wayland_geometry_roundtrips_position_unknown() {
        let parsed: WindowGeometry =
            toml::from_str("x = 0\ny = 0\nw = 800\nh = 600\nposition_known = false\n").unwrap();
        assert!(!parsed.position_known);
        assert!(parsed.is_known());
    }

    #[test]
    fn hidpi_geometry_restores_logical_layout_from_physical_size() {
        // 2× 显示器：窗口物理 2400×1600，逻辑 1200×800（pane 布局单位）。
        let saved = WindowGeometry {
            x: 0,
            y: 0,
            w: 2400,
            h: 1600,
            position_known: true,
            scale_factor: 2.0,
        };
        assert_eq!(saved.logical_size(), Some((1200.0, 800.0)));
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains("\"scale_factor\":2.0"), "{json}");
        let back: WindowGeometry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, saved);

        // 同一台 2× 显示器恢复：逻辑内容区/网格与保存时一致，不会因物理像素翻倍丢历史。
        let (logical_w, logical_h) = saved.logical_size().unwrap();
        let content = crate::content_rect(logical_w, logical_h, 0.0, crate::TabbarPos::Top);
        let (cols, rows) = crate::cell_of(content, (8, 16));
        assert_eq!((cols, rows), (150, 48));

        // 旧 v2/v3 快照没有 scale_factor：按 1.0 处理，保持旧行为。
        let legacy: WindowGeometry =
            serde_json::from_str(r#"{"x":10,"y":20,"w":800,"h":600,"position_known":true}"#)
                .unwrap();
        assert_eq!(legacy.scale_factor, 1.0);
        assert_eq!(legacy.logical_size(), Some((800.0, 600.0)));
        let plain = serde_json::to_string(&legacy).unwrap();
        assert!(!plain.contains("scale_factor"), "{plain}");
    }

    fn window(
        id: u64,
        geometry: WindowGeometry,
        maximized: bool,
        active_tab: usize,
        tabs: Vec<TabSnapshot>,
    ) -> WindowSnapshot {
        WindowSnapshot {
            id,
            geometry,
            maximized,
            active_tab,
            tabs,
        }
    }

    fn v2(windows: Vec<WindowSnapshot>) -> SnapshotV2 {
        SnapshotV2::new(windows)
    }

    fn ids(snap: &SnapshotV2) -> Vec<u64> {
        snap.windows.iter().map(|window| window.id).collect()
    }

    fn sorted_keys(map: &serde_json::Map<String, serde_json::Value>) -> Vec<&str> {
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn tree_roundtrip_preserves_shape_ratio_and_cwd() {
        // 左右分屏，右侧再上下分
        let node = Node::leaf(1)
            .split(1, Dir::Row, 2, 0.4)
            .split(2, Dir::Col, 3, 0.6);
        let snap = Tree::from_node(
            &node,
            &cwds(&[(1, Some("/tmp")), (2, None), (3, Some("/"))]),
        );

        assert_eq!(snap.leaf_count(), 3);
        assert_eq!(
            snap.leaf_cwds(),
            vec![Some("/tmp".to_string()), None, Some("/".to_string())]
        );

        // 恢复成新 id，形状必须一致
        let restored = snap.assign(&[10, 11, 12]).expect("数量一致");
        assert_eq!(restored.panes(), vec![10, 11, 12]);

        let mut rects = Vec::new();
        restored.layout(
            crate::workspace::Rect::new(0.0, 0.0, 1004.0, 100.0),
            &mut rects,
        );
        assert_eq!(rects.len(), 3);
        // 右侧从 x = 1004*0.4 + gap 开始
        assert!(
            (rects[1].1.x - (0.4 * 1000.0 + 4.0)).abs() < 0.01,
            "{:?}",
            rects[1].1
        );
        // 右侧再按 0.6 上下分
        assert!(
            (rects[2].1.y - (0.6 * 96.0 + 4.0)).abs() < 0.01,
            "{:?}",
            rects[2].1
        );
    }

    #[test]
    fn profile_ids_roundtrip_with_same_leaf_order_as_cwds() {
        let node = Node::leaf(1)
            .split(1, Dir::Row, 2, 0.4)
            .split(2, Dir::Col, 3, 0.6);
        let profiles: HashMap<PaneId, Option<u64>> = [(1, Some(7)), (2, None), (3, Some(42))]
            .into_iter()
            .collect();
        let tree = Tree::from_node_with_profiles(
            &node,
            &cwds(&[(1, Some("/tmp")), (2, None), (3, Some("/"))]),
            &profiles,
        );
        assert_eq!(tree.leaf_profiles(), vec![Some(7), None, Some(42)]);
        assert_eq!(tree.leaf_cwds().len(), tree.leaf_profiles().len());

        // assign 只重建布局，profile 关联由调用方按前序对位；形状/比例不变。
        let restored = tree.assign(&[10, 11, 12]).unwrap();
        assert_eq!(restored.panes(), vec![10, 11, 12]);
        assert_eq!(tree.leaf_profiles()[1], None);
    }

    #[test]
    fn old_snapshot_without_profile_id_is_still_readable() {
        // v1（无 profile_id）快照：serde default -> None，不能因为新增字段被拒。
        let json = r#"{
            "version": 1,
            "cols": 100,
            "rows": 30,
            "active": 0,
            "tabs": [{
                "title": "Terminal 1",
                "focused": 0,
                "tree": { "kind": "leaf", "cwd": "/tmp" }
            }]
        }"#;
        let snap: Snapshot = serde_json::from_str(json).unwrap();
        assert_eq!(snap.tabs[0].tree.leaf_profiles(), vec![None]);
        assert_eq!(
            snap.tabs[0].tree.leaf_cwds(),
            vec![Some("/tmp".to_string())]
        );
        // 旧快照没有 pinned：additive default -> false。
        assert!(!snap.tabs[0].pinned);
        // None/false 不写出键：保持快照体积/旧格式兼容。
        let text = serde_json::to_string(&snap).unwrap();
        assert!(!text.contains("profile_id"), "{text}");
        assert!(!text.contains("pinned"), "{text}");
    }

    #[test]
    fn profile_id_is_skipped_when_none_but_kept_when_some() {
        let tree = Tree::Leaf {
            cwd: Some("/tmp".into()),
            profile_id: Some(9),
            scrollback: None,
        };
        let text = serde_json::to_string(&tree).unwrap();
        assert!(text.contains("\"profile_id\":9"), "{text}");
        let back: Tree = serde_json::from_str(&text).unwrap();
        assert_eq!(back, tree);
        let empty = Tree::Leaf {
            cwd: None,
            profile_id: None,
            scrollback: None,
        };
        let text = serde_json::to_string(&empty).unwrap();
        assert!(!text.contains("profile_id"), "{text}");
    }

    #[test]
    fn assign_rejects_mismatched_ids() {
        let tree = Tree::from_node(&Node::leaf(1).split(1, Dir::Row, 2, 0.5), &cwds(&[]));
        assert!(tree.assign(&[1]).is_none());
        assert!(tree.assign(&[1, 2, 3]).is_none());
        assert!(tree.assign(&[1, 2]).is_some());
    }

    #[test]
    fn v1_loads_as_single_window_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let json = r#"{
            "version": 1,
            "cols": 132,
            "rows": 43,
            "active": 1,
            "tabs": [
                {
                    "title": "Terminal 1",
                    "focused": 0,
                    "tree": { "kind": "leaf", "cwd": "/tmp" }
                },
                {
                    "title": "Terminal 2",
                    "focused": 1,
                    "pinned": true,
                    "tree": {
                        "kind": "split",
                        "dir": "row",
                        "ratio": 0.5,
                        "a": { "kind": "leaf", "cwd": "/" },
                        "b": { "kind": "leaf", "cwd": "/home", "profile_id": 7 }
                    }
                }
            ]
        }"#;
        std::fs::write(&path, json).unwrap();

        let snap = load_v2_from(&path).expect("v1 file must load as v2");
        assert_eq!(snap.version, VERSION);
        assert_eq!(snap.windows.len(), 1);
        let window = &snap.windows[0];
        assert_eq!(window.id, LEGACY_WINDOW_ID);
        assert_eq!(window.geometry, WindowGeometry::UNKNOWN);
        assert_eq!(window.geometry, WindowGeometry::default());
        assert!(!window.maximized);
        assert_eq!(window.active_tab, 1);
        assert_eq!(window.tabs.len(), 2);
        assert_eq!(window.tabs[1].title, "Terminal 2");
        assert!(window.tabs[1].pinned);
        assert_eq!(window.tabs[1].focused, 1);
        assert_eq!(
            window.tabs[1].tree.leaf_cwds(),
            vec![Some("/".to_string()), Some("/home".to_string())]
        );
        assert_eq!(window.tabs[1].tree.leaf_profiles(), vec![None, Some(7)]);

        // 旧 API 也读得懂 v1，但字符网格没有 v2 对应字段。
        let legacy = load_from(&path).expect("legacy adapter");
        assert_eq!(legacy.version, LEGACY_VERSION);
        assert_eq!(
            (legacy.cols, legacy.rows),
            (0, 0),
            "v1 grid is not representable in v2"
        );
        assert_eq!(legacy.active, 1);
        assert_eq!(legacy.tabs, window.tabs);
    }

    #[test]
    fn v2_roundtrip_preserves_windows_geometry_maximized_and_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = window(
            1,
            geometry(-1920, 40, 1280, 720),
            true,
            1,
            vec![
                tab("A", 0, false, leaf(Some("/tmp"), None)),
                tab("B", 0, true, leaf(None, Some(9))),
            ],
        );
        let second = window(
            2,
            geometry(100, 120, 800, 600),
            false,
            0,
            vec![tab("C", 0, false, leaf(Some("/"), None))],
        );
        // 输入乱序，落盘/读回都按 id 稳定排序。
        let snap = v2(vec![second.clone(), first.clone()]);
        save_v2_to(&path, &snap).unwrap();
        assert!(!tmp_path(&path).exists(), "tmp file must be renamed away");
        assert!(
            !backup_path(&path).exists(),
            "first save has no previous generation"
        );

        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"].as_u64(), Some(VERSION as u64));
        assert_eq!(raw["windows"].as_array().unwrap().len(), 2);
        assert_eq!(raw["windows"][0]["id"].as_u64(), Some(1));
        assert_eq!(raw["windows"][1]["id"].as_u64(), Some(2));
        assert_eq!(raw["windows"][0]["geometry"]["x"].as_i64(), Some(-1920));
        assert_eq!(raw["windows"][0]["geometry"]["y"].as_i64(), Some(40));
        assert_eq!(raw["windows"][0]["geometry"]["w"].as_u64(), Some(1280));
        assert_eq!(raw["windows"][0]["geometry"]["h"].as_u64(), Some(720));
        assert_eq!(raw["windows"][0]["maximized"].as_bool(), Some(true));
        assert_eq!(raw["windows"][0]["active_tab"].as_u64(), Some(1));
        assert_eq!(raw["windows"][0]["tabs"].as_array().unwrap().len(), 2);
        assert_eq!(raw["windows"][1]["tabs"].as_array().unwrap().len(), 1);

        let back = load_v2_from(&path).expect("v2 roundtrip");
        assert_eq!(back, v2(vec![first, second]));
        assert_eq!(back.windows[0].geometry, geometry(-1920, 40, 1280, 720));
        assert!(back.windows[0].maximized);
        assert_eq!(back.windows[0].tabs.len(), 2);
        assert_eq!(back.windows[1].tabs.len(), 1);

        // 第二次保存生成上一代 .bak。
        let newer = v2(vec![window(
            3,
            WindowGeometry::UNKNOWN,
            false,
            0,
            Vec::new(),
        )]);
        save_v2_to(&path, &newer).unwrap();
        assert!(backup_path(&path).is_file());
        assert!(!tmp_path(&path).exists());
        assert_eq!(load_v2_from(&path), Some(newer));
    }

    #[test]
    fn window_order_is_normalized_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let unsorted = SnapshotV2 {
            version: VERSION,
            windows: vec![
                window(30, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
                window(10, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
                window(20, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
            ],
        };
        save_v2_to(&path, &unsorted).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let raw_ids: Vec<u64> = raw["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|window| window["id"].as_u64().unwrap())
            .collect();
        assert_eq!(raw_ids, vec![10, 20, 30], "disk order must be stable");

        let back = load_v2_from(&path).unwrap();
        assert_eq!(ids(&back), vec![10, 20, 30]);
        assert_eq!(ids(&SnapshotV2::new(unsorted.windows)), vec![10, 20, 30]);
    }

    #[test]
    fn restorable_windows_skip_empty_and_clamp_active_tab() {
        let snap = v2(vec![
            window(
                3,
                geometry(-10, 20, 900, 700),
                true,
                9, // 越界：必须 clamp 到最后一个 tab
                vec![
                    tab("a", 1, false, leaf(Some("/tmp"), None)),
                    tab("b", 0, false, leaf(None, None)),
                ],
            ),
            // 刚创建还没建 Tab 的空窗口：不恢复，避免启动多个空壳窗口。
            window(1, geometry(0, 0, 800, 600), false, 0, Vec::new()),
            window(
                2,
                geometry(30, 40, 1024, 768),
                false,
                0,
                vec![tab("c", 0, false, leaf(None, None))],
            ),
        ]);

        let plan = snap.restorable_windows();
        assert_eq!(ids(&SnapshotV2::new(plan.clone())), vec![2, 3]);
        assert_eq!(plan[0].active_tab, 0);
        assert_eq!(plan[1].active_tab, 1, "active_tab must be clamped");
        assert_eq!(plan[1].geometry, geometry(-10, 20, 900, 700));
        assert!(plan[1].maximized);
        assert_eq!(plan[1].tabs.len(), 2);
        // 原快照不被恢复计划修改。
        assert_eq!(
            snap.windows
                .iter()
                .find(|window| window.id == 3)
                .map(|window| window.active_tab),
            Some(9)
        );
    }

    #[test]
    fn restorable_windows_are_capped_for_corrupt_files() {
        let windows = (1..=MAX_RESTORE_WINDOWS as u64 + 3)
            .map(|id| {
                window(
                    id,
                    WindowGeometry::UNKNOWN,
                    false,
                    0,
                    vec![tab("t", 0, false, leaf(None, None))],
                )
            })
            .collect();
        let plan = v2(windows).restorable_windows();
        assert_eq!(plan.len(), MAX_RESTORE_WINDOWS);
        assert_eq!(plan[0].id, 1);
        assert_eq!(
            plan.last().map(|window| window.id),
            Some(MAX_RESTORE_WINDOWS as u64)
        );
    }

    #[test]
    fn v1_file_roundtrips_through_v2_disk_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let json = r#"{
            "version": 1,
            "cols": 100,
            "rows": 30,
            "active": 1,
            "tabs": [
                {
                    "title": "one",
                    "focused": 0,
                    "tree": { "kind": "leaf", "cwd": "/tmp" }
                },
                {
                    "title": "two",
                    "focused": 1,
                    "tree": {
                        "kind": "split",
                        "dir": "col",
                        "ratio": 0.3,
                        "a": { "kind": "leaf", "cwd": "/" },
                        "b": { "kind": "leaf", "cwd": "/home" }
                    }
                }
            ]
        }"#;
        std::fs::write(&path, json).unwrap();

        let migrated = load_v2_from(&path).expect("v1 migration");
        assert_eq!(migrated.version, VERSION);
        assert_eq!(migrated.windows.len(), 1);
        assert_eq!(migrated.windows[0].geometry, WindowGeometry::UNKNOWN);
        assert_eq!(migrated.windows[0].active_tab, 1);
        assert_eq!(migrated.windows[0].tabs.len(), 2);

        // v1 → v2 落盘 → 再读：内容不变，版本变成 2。
        save_v2_to(&path, &migrated).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"].as_u64(), Some(VERSION as u64));
        assert!(raw.get("windows").is_some());
        assert!(raw.get("cols").is_none(), "v2 must not write v1 grid");
        let back = load_v2_from(&path).unwrap();
        assert_eq!(back, migrated);
        assert_eq!(
            back.restorable_windows()[0].geometry,
            WindowGeometry::UNKNOWN,
            "v1 has no pixel geometry; restore must use platform defaults"
        );
    }

    #[test]
    fn empty_windows_is_a_valid_v2_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let empty = SnapshotV2 {
            version: VERSION,
            windows: Vec::new(),
        };
        save_v2_to(&path, &empty).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["windows"].as_array().unwrap().len(), 0);
        assert_eq!(load_v2_from(&path), Some(empty));

        // 旧单窗口 API 没有窗口可恢复；文件不能被删。
        assert!(load_from(&path).is_none());
        assert!(path.is_file());
    }

    #[test]
    fn tabs_count_is_preserved_per_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let snap = v2(vec![
            window(1, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
            window(
                2,
                geometry(1, 2, 3, 4),
                false,
                2,
                vec![
                    tab("a", 0, false, leaf(None, None)),
                    tab("b", 0, false, leaf(None, None)),
                    tab("c", 0, false, leaf(None, None)),
                ],
            ),
            window(
                3,
                geometry(5, 6, 7, 8),
                true,
                3,
                vec![
                    tab("d", 0, false, leaf(None, None)),
                    tab("e", 0, false, leaf(None, None)),
                    tab("f", 0, false, leaf(None, None)),
                    tab("g", 0, false, leaf(None, None)),
                ],
            ),
        ]);
        save_v2_to(&path, &snap).unwrap();
        let back = load_v2_from(&path).unwrap();
        assert_eq!(
            back.windows
                .iter()
                .map(|window| window.tabs.len())
                .collect::<Vec<_>>(),
            vec![0, 3, 4]
        );
        assert_eq!(back.windows[1].active_tab, 2);
        assert_eq!(back.windows[2].active_tab, 3);
    }

    #[test]
    fn bad_json_unknown_version_and_duplicate_ids_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");

        assert!(load_v2_from(&path).is_none(), "missing file");
        std::fs::write(&path, b"{oops").unwrap();
        assert!(load_v2_from(&path).is_none(), "torn JSON");
        std::fs::write(&path, br#"{"version":4,"windows":[]}"#).unwrap();
        assert!(load_v2_from(&path).is_none(), "future version");
        std::fs::write(&path, br#"{"version":2}"#).unwrap();
        assert!(load_v2_from(&path).is_none(), "missing windows");
        std::fs::write(
            &path,
            br#"{"version":2,"windows":[{"id":1,"geometry":{"x":0,"y":0,"w":1,"h":1},"maximized":false,"active_tab":0,"tabs":[]},{"id":1,"geometry":{"x":0,"y":0,"w":1,"h":1},"maximized":false,"active_tab":0,"tabs":[]}]}"#,
        )
        .unwrap();
        assert!(load_v2_from(&path).is_none(), "duplicate window ids");
        std::fs::write(
            &path,
            br#"{"version":2,"windows":[{"id":1,"geometry":{"x":0,"y":0},"maximized":false,"active_tab":0,"tabs":[]}]}"#,
        )
        .unwrap();
        assert!(load_v2_from(&path).is_none(), "incomplete geometry");
    }

    #[test]
    fn backup_fallback_restores_previous_v2_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = v2(vec![window(
            1,
            geometry(10, 20, 800, 600),
            false,
            0,
            vec![tab("first", 0, false, leaf(Some("/tmp"), None))],
        )]);
        let second = v2(vec![window(
            2,
            geometry(30, 40, 1024, 768),
            true,
            0,
            Vec::new(),
        )]);
        save_v2_to(&path, &first).unwrap();
        save_v2_to(&path, &second).unwrap();
        assert!(backup_path(&path).is_file());

        std::fs::write(&path, b"{corrupt").unwrap();
        assert_eq!(load_v2_from(&path), Some(first.clone()));
        assert_eq!(
            load_from(&path).map(|snap| snap.tabs),
            Some(first.windows[0].tabs.clone())
        );

        // 未知版本同样回退上一代。
        std::fs::write(&path, br#"{"version":9,"windows":[]}"#).unwrap();
        assert_eq!(load_v2_from(&path), Some(first.clone()));

        // 没有 backup 的坏主文件安全返回 None。
        std::fs::remove_file(backup_path(&path)).unwrap();
        std::fs::write(&path, b"{corrupt").unwrap();
        assert!(load_v2_from(&path).is_none());
    }

    #[test]
    fn corrupt_primary_does_not_overwrite_good_backup_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = v2(vec![window(
            1,
            geometry(10, 20, 800, 600),
            false,
            0,
            vec![tab("first", 0, false, leaf(Some("/tmp"), None))],
        )]);
        let third = v2(vec![window(
            3,
            geometry(50, 60, 1000, 700),
            false,
            0,
            vec![tab("third", 0, false, leaf(Some("/tmp"), None))],
        )]);
        save_v2_to(&path, &first).unwrap();
        // 第二次保存才生成上一代备份。
        save_v2_to(&path, &first).unwrap();
        let good_backup = std::fs::read(backup_path(&path)).unwrap();
        std::fs::write(&path, b"{corrupt").unwrap();
        save_v2_to(&path, &third).unwrap();
        assert_eq!(load_v2_from(&path), Some(third), "新主快照应正常写入");
        assert_eq!(
            std::fs::read(backup_path(&path)).unwrap(),
            good_backup,
            "坏主文件不能覆盖好备份"
        );
    }

    #[test]
    fn backup_fallback_can_migrate_a_v1_previous_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let v1 = r#"{"version":1,"cols":80,"rows":24,"active":0,"tabs":[{"title":"old","focused":0,"tree":{"kind":"leaf","cwd":"/tmp"}}]}"#;
        std::fs::write(&path, v1).unwrap();
        let fresh = v2(vec![window(
            1,
            geometry(0, 0, 1200, 800),
            false,
            0,
            Vec::new(),
        )]);
        save_v2_to(&path, &fresh).unwrap(); // v1 成为上一代
        std::fs::write(&path, b"{torn").unwrap();

        let recovered = load_v2_from(&path).expect("v1 backup must be migrated");
        assert_eq!(recovered.windows.len(), 1);
        assert_eq!(recovered.windows[0].geometry, WindowGeometry::UNKNOWN);
        assert_eq!(recovered.windows[0].tabs.len(), 1);
        assert_eq!(recovered.windows[0].tabs[0].title, "old");
    }

    #[test]
    fn legacy_api_writes_v2_and_keeps_tabs_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let legacy = Snapshot {
            version: LEGACY_VERSION,
            cols: 120,
            rows: 32,
            active: 1,
            tabs: vec![
                tab("Terminal 1", 0, false, leaf(Some("/tmp"), None)),
                tab("Terminal 2", 1, true, leaf(None, Some(7))),
            ],
        };
        save_to(&path, &legacy).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"].as_u64(), Some(VERSION as u64));
        assert_eq!(raw["windows"].as_array().unwrap().len(), 1);
        assert_eq!(raw["windows"][0]["tabs"].as_array().unwrap().len(), 2);

        let back = load_from(&path).expect("legacy load");
        assert_eq!(back.version, LEGACY_VERSION);
        assert_eq!(back.active, 1);
        assert_eq!(back.tabs, legacy.tabs);
        assert_eq!((back.cols, back.rows), (0, 0), "v1 grid has no v2 field");
    }

    #[test]
    fn legacy_load_refuses_multi_window_v2_and_preserves_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let snap = v2(vec![
            window(
                1,
                WindowGeometry::UNKNOWN,
                false,
                0,
                vec![tab("one", 0, false, leaf(None, None))],
            ),
            window(
                2,
                WindowGeometry::UNKNOWN,
                false,
                0,
                vec![tab("two", 0, false, leaf(None, None))],
            ),
        ]);
        save_v2_to(&path, &snap).unwrap();

        // 旧启动路径若只恢复 window[0] 再 clear()，会删掉第二个窗口；必须拒绝。
        assert!(load_from(&path).is_none());
        assert!(
            path.is_file(),
            "legacy load must not delete multi-window data"
        );
        assert_eq!(load_v2_from(&path), Some(snap));
    }

    #[test]
    fn v2_json_contains_only_layout_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let snap = v2(vec![window(
            1,
            geometry(1, 2, 3, 4),
            false,
            0,
            vec![tab("T", 0, true, leaf(Some("/tmp"), Some(5)))],
        )]);
        save_v2_to(&path, &snap).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();

        assert_eq!(
            sorted_keys(value.as_object().unwrap()),
            vec!["version", "windows"]
        );
        let window = value["windows"][0].as_object().unwrap();
        assert_eq!(
            sorted_keys(window),
            vec!["active_tab", "geometry", "id", "maximized", "tabs"]
        );
        assert_eq!(
            sorted_keys(window["geometry"].as_object().unwrap()),
            vec!["h", "position_known", "w", "x", "y"]
        );
        let tab = window["tabs"][0].as_object().unwrap();
        assert_eq!(sorted_keys(tab), vec!["focused", "pinned", "title", "tree"]);
        assert_eq!(
            sorted_keys(tab["tree"].as_object().unwrap()),
            vec!["cwd", "kind", "profile_id"]
        );

        // 布局之外的东西（进程/scrollback/凭据）不得进入快照。
        let lower = text.to_ascii_lowercase();
        for forbidden in [
            "scrollback",
            "pid",
            "process",
            "password",
            "credential",
            "token",
        ] {
            assert!(
                !lower.contains(forbidden),
                "must not persist {forbidden}: {text}"
            );
        }
    }

    #[test]
    fn save_v2_rejects_wrong_version_and_duplicate_window_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let wrong = SnapshotV2 {
            version: LEGACY_VERSION,
            windows: Vec::new(),
        };
        let error = save_v2_to(&path, &wrong).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!path.exists(), "invalid snapshot must not create a file");

        let duplicate = SnapshotV2 {
            version: VERSION,
            windows: vec![
                window(7, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
                window(7, WindowGeometry::UNKNOWN, false, 0, Vec::new()),
            ],
        };
        assert!(save_v2_to(&path, &duplicate).is_err());
        assert!(!path.exists());
    }

    /// 写盘失败（权限拒绝；ENOSPC 走同一条 tmp 写入错误路径）时：
    /// 旧快照原样保留、不留下半截 tmp、读回仍是上一代。
    #[test]
    fn write_failure_keeps_previous_snapshot_and_leaves_no_tmp() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // root 下 0o500 目录依然可写，跳过而不是假失败。
            if unsafe { libc::geteuid() } == 0 {
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.json");
            let good = SnapshotV2 {
                version: VERSION,
                windows: vec![window(1, WindowGeometry::UNKNOWN, false, 0, Vec::new())],
            };
            save_v2_to(&path, &good).unwrap();
            let before = std::fs::read(&path).unwrap();

            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
            let newer = SnapshotV2 {
                version: VERSION,
                windows: vec![window(2, WindowGeometry::UNKNOWN, false, 0, Vec::new())],
            };
            let error = save_v2_to(&path, &newer).unwrap_err();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read(&path).unwrap(), before, "旧快照必须原样保留");
            assert_eq!(load_v2_from(&path), Some(good));
            assert!(!tmp_path(&path).exists(), "失败后不能留下 tmp 文件");
        }
    }

    /// 主快照被截断 → 回退上一代 `.bak`；`.bak` 也坏 → None（不崩）。
    #[test]
    fn truncated_primary_recovers_from_previous_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = SnapshotV2 {
            version: VERSION,
            windows: vec![window(1, WindowGeometry::UNKNOWN, false, 0, Vec::new())],
        };
        let second = SnapshotV2 {
            version: VERSION,
            windows: vec![window(2, WindowGeometry::UNKNOWN, false, 0, Vec::new())],
        };
        save_v2_to(&path, &first).unwrap();
        save_v2_to(&path, &second).unwrap();
        assert!(backup_path(&path).is_file(), "第二次保存应生成上一代 .bak");
        assert_eq!(load_v2_from(&path), Some(second));

        // 半截 JSON：解析失败，回退 .bak
        std::fs::write(&path, b"{\"version\":2,\"windows\":[").unwrap();
        assert_eq!(load_v2_from(&path), Some(first.clone()));

        // 主文件与备份都坏：返回 None，启动方回退新 Tab
        std::fs::write(backup_path(&path), b"garbage").unwrap();
        assert!(load_v2_from(&path).is_none());
    }

    #[test]
    fn bad_or_empty_snapshot_never_blocks_new_tab_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");

        // 不存在 / 半截 JSON / 未知版本：都返回 None，启动方据此新建普通 Tab。
        assert!(load_from(&path).is_none());
        std::fs::write(&path, b"{oops").unwrap();
        assert!(load_from(&path).is_none());
        let future = SnapshotV2 {
            version: VERSION + 1,
            windows: Vec::new(),
        };
        std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
        assert!(load_v2_from(&path).is_none());
        assert!(load_from(&path).is_none());

        // 合法但空 windows：v2 可读，旧单窗口 API 没有窗口可恢复。
        let empty = SnapshotV2 {
            version: VERSION,
            windows: Vec::new(),
        };
        save_v2_to(&path, &empty).unwrap();
        assert_eq!(load_v2_from(&path), Some(empty));
        assert!(load_from(&path).is_none());

        // 旧 API 空 tabs 快照：仍然能读回，恢复端检查 tabs 后回退新 Tab。
        let empty_tabs = Snapshot {
            version: LEGACY_VERSION,
            cols: 80,
            rows: 24,
            active: 0,
            tabs: Vec::new(),
        };
        save_to(&path, &empty_tabs).unwrap();
        let loaded = load_from(&path).unwrap();
        assert!(loaded.tabs.is_empty());
    }

    #[test]
    fn crash_streak_bumps_on_unclean_and_resets_on_clean() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        assert_eq!(crash_streak_at(&path), 0);

        // 第一次异常退出：0 -> 1
        assert_eq!(bump_crash_streak_at(&path), 1);
        // 同一次启动内的重复调用（后端回退会 exec 自身）不再累加
        assert_eq!(bump_crash_streak_at(&path), 1);

        // 模拟“下一次启动”：把时间戳改成很久以前，才会继续累加
        std::fs::write(crash_streak_path(&path), b"1 1").unwrap();
        assert_eq!(bump_crash_streak_at(&path), 2);
        assert_eq!(crash_streak_at(&path), 2);

        // 饱和：手改成 255 也不会溢出（旧格式无时间戳，允许立即 +1）
        std::fs::write(crash_streak_path(&path), b"255").unwrap();
        assert_eq!(bump_crash_streak_at(&path), 255);

        // 正常退出清零
        let _ = std::fs::remove_file(crash_streak_path(&path));
        assert_eq!(crash_streak_at(&path), 0);

        // 坏内容按 0 处理
        std::fs::write(crash_streak_path(&path), b"nonsense").unwrap();
        assert_eq!(crash_streak_at(&path), 0);
    }

    #[test]
    fn running_marker_reports_unclean_and_clean_exit() {
        let dir = std::env::temp_dir().join(format!("rt-session-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.json");
        assert!(!was_unclean_at(&path));
        mark_running_at(&path).unwrap();
        assert!(was_unclean_at(&path));
        // A second mark is harmless and updates the pid line.
        mark_running_at(&path).unwrap();
        assert!(was_unclean_at(&path));
        std::fs::remove_file(running_path(&path)).unwrap();
        assert!(!was_unclean_at(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unclean_marker_restores_latest_scrollback_autosave_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        // 模拟运行中的 primary：进程启动时写 running marker。
        mark_running_at(&path).unwrap();
        assert!(was_unclean_at(&path));

        let mut encode_budget = ScrollbackEncodeBudget::new();
        let raw = codec_snapshot(16, 2, 5);
        let blob = ScrollbackBlob::encode(&raw, &mut encode_budget).unwrap();
        let mut tree = leaf(Some("/work"), Some(3));
        assert!(tree.attach_scrollbacks(&[Some(blob)]));
        let saved = v2(vec![window(
            1,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("crash", 0, false, tree)],
        )]);
        // 周期 scrollback autosave 成功写盘后进程被硬杀：没有 mark_clean/退出保存。
        // 写两次让上一代 .bak 也是含 scrollback 的完整 v3 快照。
        save_v2_to(&path, &saved).unwrap();
        save_v2_to(&path, &saved).unwrap();
        assert!(was_unclean_at(&path), "硬崩溃后 running marker 必须保留");

        // 下次启动：检测到 unclean，读取最近安全快照并恢复 scrollback。
        let recovered = load_v2_from(&path).expect("recover latest autosave after crash");
        assert_eq!(recovered, saved);
        let restored_blob = recovered.windows[0].tabs[0].tree.leaf_scrollbacks()[0]
            .clone()
            .expect("scrollback survives crash");
        let decoded = restored_blob
            .decode(&mut ScrollbackDecodeBudget::new())
            .unwrap();
        assert_eq!(decoded.history.len(), 5);
        assert_eq!(decoded.visible.len(), 2);
        assert_eq!(decoded.cols, 16);
        // layout_only 投影不包含 scrollback（2s 布局 autosave 去重用）。
        assert_eq!(
            recovered.layout_only().windows[0].tabs[0]
                .tree
                .leaf_scrollbacks(),
            vec![None]
        );

        // 主快照损坏时仍回退 .bak（上一代也完整可读且保留 scrollback）。
        std::fs::write(&path, b"{torn").unwrap();
        let fallback = load_v2_from(&path).expect("fallback to .bak after torn primary");
        assert_eq!(fallback, saved);
        assert!(fallback.windows[0].tabs[0].tree.leaf_scrollbacks()[0].is_some());

        // 正常退出清除 marker，下次启动不再误判为 crash。
        let _ = std::fs::remove_file(running_path(&path));
        assert!(!was_unclean_at(&path));
    }

    #[test]
    fn cwd_of_self_matches_current_dir() {
        let pid = std::process::id();
        let cwd = cwd_of(pid).expect("/proc/self/cwd");
        let expected = std::env::current_dir().unwrap();
        assert_eq!(PathBuf::from(cwd), expected);
    }

    #[test]
    fn cwd_of_dead_pid_is_none() {
        // 1 号进程的 cwd 可能不可读，但绝不会 panic；这里只验证不 panic 的语义。
        let _ = cwd_of(u32::MAX);
    }

    #[test]
    fn restore_boundaries_distinguish_layout_from_processes_and_connections() {
        for zh in [true, false] {
            let b = restore_boundaries(zh);
            assert_eq!(b.restored.len(), 3);
            assert_eq!(b.not_restored.len(), 3);
            let text = restore_boundaries_text(zh);
            // 关键口径必须出现在用户可见文案里：新 shell / 历史 / 远端不自动连。
            if zh {
                assert!(text.contains("新的 shell"), "{text}");
                assert!(text.contains("滚动历史"), "{text}");
                assert!(text.contains("不自动建连"), "{text}");
                assert!(text.contains("分屏布局"), "{text}");
            } else {
                assert!(text.contains("new shell"), "{text}");
                assert!(text.contains("Scrollback"), "{text}");
                assert!(text.contains("never auto-connect"), "{text}");
                assert!(text.contains("Split layout"), "{text}");
            }
        }
        // 文案本身不得暗示“恢复进程”。
        assert!(!restore_boundaries_text(true).contains("恢复进程"));
    }

    #[test]
    fn restore_boundaries_opt_in_mentions_remote_reconnect_policy() {
        for zh in [true, false] {
            assert_eq!(
                restore_boundaries_text_with(zh, false),
                restore_boundaries_text(zh),
                "默认口径必须保持不变"
            );
            let opt_in = restore_boundaries_text_with(zh, true);
            if zh {
                assert!(opt_in.contains("重连"), "{opt_in}");
                assert!(opt_in.contains("回退普通 shell"), "{opt_in}");
                assert!(opt_in.contains("known_hosts"), "{opt_in}");
                assert!(!opt_in.contains("不自动建连"), "{opt_in}");
            } else {
                assert!(opt_in.contains("reconnect"), "{opt_in}");
                assert!(opt_in.contains("plain shell"), "{opt_in}");
                assert!(opt_in.contains("known_hosts"), "{opt_in}");
                assert!(!opt_in.contains("never auto-connect"), "{opt_in}");
            }
            assert!(!opt_in.contains("恢复进程"));
        }
    }

    // ------------------------------------------------------- v3 scrollback codec

    fn codec_snapshot(cols: u16, rows: u16, history: usize) -> ScrollbackSnapshot {
        use xtervo_core::{CellSnapshot, CursorSnapshot, LineSnapshot};
        let line = |text: &str| LineSnapshot {
            cells: (0..cols as usize)
                .map(|index| {
                    let mut cell = CellSnapshot::default();
                    cell.ch = text.chars().nth(index).unwrap_or(' ');
                    cell
                })
                .collect(),
            zerowidth: Vec::new(),
        };
        ScrollbackSnapshot {
            version: xtervo_core::SNAPSHOT_VERSION,
            cols,
            rows,
            history_limit: history,
            truncated_history: 0,
            history: (0..history)
                .map(|index| line(&format!("history-{index}")))
                .collect(),
            visible: (0..rows as usize)
                .map(|index| line(&format!("visible-{index}")))
                .collect(),
            cursor: CursorSnapshot {
                row: 0,
                col: 3,
                pending_wrap: false,
            },
        }
    }

    #[test]
    fn scrollback_codec_roundtrip_and_cell_budget() {
        let snapshot = codec_snapshot(20, 3, 10);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let blob = ScrollbackBlob::encode(&snapshot, &mut encode_budget).expect("encode");
        assert_eq!(blob.codec, SCROLLBACK_CODEC);
        assert_eq!((blob.cols, blob.rows), (20, 3));
        assert!(!blob.truncated_history);
        // 13 行 × 20 列全部计入会话单元格预算。
        assert_eq!(encode_budget.consumed(), (10 + 3) * 20);

        let mut decode_budget = ScrollbackDecodeBudget::new();
        let decoded = blob.decode(&mut decode_budget).expect("decode");
        assert_eq!(decoded, snapshot);
        assert!(decode_budget.remaining_bytes() < MAX_SCROLLBACK_DECOMPRESSED_BYTES_PER_SESSION);
    }

    #[test]
    fn scrollback_codec_corruption_is_rejected_without_panic() {
        let snapshot = codec_snapshot(12, 2, 2);
        let mut budget = ScrollbackEncodeBudget::new();
        let valid = ScrollbackBlob::encode(&snapshot, &mut budget).expect("encode");

        let mut unknown = valid.clone();
        unknown.codec = "zstd+hex".into();
        assert!(matches!(
            unknown.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::UnsupportedCodec(_))
        ));

        let mut bad_base64 = valid.clone();
        bad_base64.data = "!!!not-base64!!!".into();
        assert!(matches!(
            bad_base64.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::Corrupt(_))
        ));

        let mut not_gzip = valid.clone();
        not_gzip.data = base64::engine::general_purpose::STANDARD.encode(b"this is not gzip data");
        assert!(matches!(
            not_gzip.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::Corrupt(_))
        ));

        // 合法 gzip 但 JSON 不是 ScrollbackSnapshot。
        let mut bad_json = valid.clone();
        bad_json.data = base64::engine::general_purpose::STANDARD.encode(gzip(b"{}").unwrap());
        assert!(matches!(
            bad_json.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::Corrupt(_))
        ));

        // 截断的 gzip 末尾：read_to_end 失败，同样只丢该 leaf。
        let mut truncated = valid.clone();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(valid.data.as_bytes())
            .unwrap();
        truncated.data =
            base64::engine::general_purpose::STANDARD.encode(&bytes[..bytes.len() / 2]);
        assert!(truncated
            .decode(&mut ScrollbackDecodeBudget::new())
            .is_err());

        // 尺寸标记与 JSON 内快照不一致：损坏，不交给 core。
        let mut mismatch = valid;
        mismatch.cols += 1;
        assert!(matches!(
            mismatch.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::Corrupt(_))
        ));
    }

    #[test]
    fn scrollback_codec_enforces_leaf_and_session_limits() {
        // 压缩后上限：base64 长度先被拒绝，不分配/解压超限数据。
        let oversized = vec![0u8; MAX_SCROLLBACK_COMPRESSED_BYTES + 1];
        let mut over_compressed = ScrollbackBlob {
            codec: SCROLLBACK_CODEC.into(),
            cols: 1,
            rows: 1,
            truncated_history: false,
            data: base64::engine::general_purpose::STANDARD.encode(oversized),
        };
        assert!(matches!(
            over_compressed.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::TooLarge { .. })
        ));

        // 解压后上限：合法 gzip 但解压内容超过 8 MiB。
        let huge = vec![b' '; MAX_SCROLLBACK_DECOMPRESSED_BYTES + 1];
        over_compressed.data =
            base64::engine::general_purpose::STANDARD.encode(gzip(&huge).unwrap());
        assert!(matches!(
            over_compressed.decode(&mut ScrollbackDecodeBudget::new()),
            Err(ScrollbackCodecError::TooLarge {
                stage: "解压后",
                ..
            })
        ));

        // 会话总预算：剩余不足时拒绝该 leaf；布局不受影响。
        let snapshot = codec_snapshot(8, 1, 1);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let blob = ScrollbackBlob::encode(&snapshot, &mut encode_budget).unwrap();
        let mut decode_budget = ScrollbackDecodeBudget::new();
        decode_budget.remaining_bytes = 1;
        assert!(matches!(
            blob.decode(&mut decode_budget),
            Err(ScrollbackCodecError::SessionBudgetExceeded { .. })
        ));

        // 写盘预算不足：可见屏保留，历史行从最旧开始丢弃并标记 truncated。
        let mut tight = ScrollbackEncodeBudget::new();
        tight.remaining_cells = 8; // 正好等于可见屏（8 列 × 1 行）
        let trimmed = ScrollbackBlob::encode(&snapshot, &mut tight).expect("visible only");
        assert!(trimmed.truncated_history);
        assert_eq!(tight.remaining_cells(), 0);
        let decoded = trimmed
            .decode(&mut ScrollbackDecodeBudget::new())
            .expect("decode visible only");
        assert!(decoded.history.is_empty());
        assert_eq!(decoded.visible, snapshot.visible);
        assert_eq!(decoded.truncated_history, snapshot.history.len());
    }

    #[test]
    fn v2_snapshot_without_scrollback_is_readable_and_v3_is_additive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        // 手写 v2：没有 scrollback 键，布局必须照旧可读。
        let v2_json = r#"{
            "version": 2,
            "windows": [{
                "id": 1,
                "geometry": {"x": 1, "y": 2, "w": 800, "h": 600, "position_known": true},
                "maximized": false,
                "active_tab": 0,
                "tabs": [{
                    "title": "old",
                    "focused": 0,
                    "tree": {"kind": "leaf", "cwd": "/tmp"}
                }]
            }]
        }"#;
        std::fs::write(&path, v2_json).unwrap();
        let loaded = load_v2_from(&path).expect("v2 must load");
        assert_eq!(loaded.version, VERSION);
        assert_eq!(
            loaded.windows[0].tabs[0].tree.leaf_scrollbacks(),
            vec![None]
        );

        // v3 写盘：scrollback 只在 Some 时出现，v2 字段/布局保持原样。
        let snapshot = codec_snapshot(20, 2, 3);
        let mut budget = ScrollbackEncodeBudget::new();
        let blob = ScrollbackBlob::encode(&snapshot, &mut budget).unwrap();
        let mut tree = leaf(Some("/tmp"), Some(7));
        assert!(tree.attach_scrollbacks(&[Some(blob.clone())]));
        assert_eq!(tree.leaf_scrollbacks(), vec![Some(blob.clone())]);
        assert!(!tree.attach_scrollbacks(&[]), "数量不符不能改树");
        let v3 = v2(vec![window(
            1,
            geometry(1, 2, 800, 600),
            false,
            0,
            vec![tab("T", 0, false, tree)],
        )]);
        save_v2_to(&path, &v3).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"].as_u64(), Some(VERSION as u64));
        let leaf_json = &raw["windows"][0]["tabs"][0]["tree"];
        assert_eq!(leaf_json["scrollback"]["codec"], SCROLLBACK_CODEC);
        assert_eq!(leaf_json["scrollback"]["cols"].as_u64(), Some(20));
        assert_eq!(leaf_json["cwd"], "/tmp");
        assert_eq!(leaf_json["profile_id"].as_u64(), Some(7));
        assert_eq!(load_v2_from(&path), Some(v3));

        // 布局-only 保存（opt-in 关闭）：仍是 v3，但不含 scrollback 键/文本。
        let layout_only = v2(vec![window(
            1,
            geometry(1, 2, 800, 600),
            false,
            0,
            vec![tab("T", 0, false, leaf(Some("/tmp"), None))],
        )]);
        save_v2_to(&path, &layout_only).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("scrollback"), "{text}");
        assert_eq!(
            load_v2_from(&path).unwrap().windows[0].tabs[0]
                .tree
                .leaf_scrollbacks(),
            vec![None]
        );
    }

    #[test]
    fn session_v3_roundtrips_100_history_lines_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let snapshot = codec_snapshot(80, 24, 100);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let blob = ScrollbackBlob::encode(&snapshot, &mut encode_budget).unwrap();
        let mut tree = leaf(Some("/tmp"), None);
        assert!(tree.attach_scrollbacks(&[Some(blob)]));
        let saved = v2(vec![window(
            1,
            geometry(0, 0, 1200, 800),
            false,
            0,
            vec![tab("100 lines", 0, false, tree)],
        )]);
        save_v2_to(&path, &saved).unwrap();

        let loaded = load_v2_from(&path).expect("v3 readback");
        let blob = loaded.windows[0].tabs[0].tree.leaf_scrollbacks()[0]
            .clone()
            .expect("scrollback blob");
        let decoded = blob
            .decode(&mut ScrollbackDecodeBudget::new())
            .expect("decode 100 lines");
        assert_eq!(decoded.history.len(), 100);
        assert_eq!(decoded.visible.len(), 24);
        let first: String = decoded.history[0].cells.iter().map(|c| c.ch).collect();
        let last: String = decoded.history[99].cells.iter().map(|c| c.ch).collect();
        assert!(first.trim_end().starts_with("history-0"));
        assert!(last.trim_end().starts_with("history-99"));
        // core 侧的 100 行恢复由 crates/core/tests/scrollback.rs 覆盖；这里
        // 锁定 session 文件里的 100 行经 encode/decode 后逐行仍在。
        assert!(decoded
            .history
            .iter()
            .all(|line| line.cells.iter().any(|cell| cell.ch != ' ')));
    }

    #[test]
    fn decode_leaf_scrollbacks_respects_opt_out_and_isolates_bad_leaf() {
        fn leaf_with(blob: Option<ScrollbackBlob>) -> Tree {
            Tree::Leaf {
                cwd: None,
                profile_id: None,
                scrollback: blob,
            }
        }
        let snapshot = codec_snapshot(24, 2, 5);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let good = ScrollbackBlob::encode(&snapshot, &mut encode_budget).unwrap();
        let mut bad = good.clone();
        bad.data = "!!!".into();
        let tree = Tree::Split {
            dir: SplitDir::Row,
            ratio: 0.5,
            a: Box::new(Tree::Split {
                dir: SplitDir::Col,
                ratio: 0.5,
                a: Box::new(leaf_with(Some(good))),
                b: Box::new(leaf_with(None)),
            }),
            b: Box::new(leaf_with(Some(bad))),
        };

        // opt-out（默认）：一个 blob 都不解码，预算不消耗。
        let mut budget = ScrollbackDecodeBudget::new();
        let before = budget.remaining_bytes();
        let disabled = decode_leaf_scrollbacks(&tree, false, &mut budget);
        assert_eq!(disabled, vec![None, None, None]);
        assert_eq!(budget.remaining_bytes(), before);

        // opt-in：好 leaf 恢复，坏 leaf 与 None 都只丢自己，不拖垮同 Tab 其它 leaf。
        let enabled = decode_leaf_scrollbacks(&tree, true, &mut budget);
        assert_eq!(enabled[0].as_ref().map(|s| s.history.len()), Some(5));
        assert!(enabled[1].is_none());
        assert!(enabled[2].is_none());
        assert!(budget.remaining_bytes() < before);
    }

    fn line_text(line: &xtervo_core::LineSnapshot) -> String {
        line.cells
            .iter()
            .map(|cell| cell.ch)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn letter_snapshot(
        cols: u16,
        rows: u16,
        history: &[char],
        visible: &[char],
    ) -> ScrollbackSnapshot {
        use xtervo_core::{CellSnapshot, CursorSnapshot, LineSnapshot};
        let make_line = |text: &str| {
            let mut cells: Vec<CellSnapshot> = text
                .chars()
                .take(cols as usize)
                .map(|ch| CellSnapshot {
                    ch,
                    ..CellSnapshot::default()
                })
                .collect();
            cells.resize(
                cols as usize,
                CellSnapshot {
                    ch: ' ',
                    ..CellSnapshot::default()
                },
            );
            LineSnapshot {
                cells,
                zerowidth: Vec::new(),
            }
        };
        ScrollbackSnapshot {
            version: xtervo_core::SNAPSHOT_VERSION,
            cols,
            rows,
            history_limit: history.len(),
            truncated_history: 0,
            history: history
                .iter()
                .map(|ch| make_line(&ch.to_string()))
                .collect(),
            visible: visible
                .iter()
                .map(|ch| make_line(&ch.to_string()))
                .collect(),
            cursor: CursorSnapshot {
                row: 0,
                col: 0,
                pending_wrap: false,
            },
        }
    }

    #[test]
    fn trimming_history_keeps_newest_suffix_not_oldest_prefix() {
        // history 顺序是“最旧 → 最新”：A B C D，保留 2 行必须是 C D（紧邻可见屏）。
        let snapshot = letter_snapshot(4, 1, &['A', 'B', 'C', 'D'], &['V']);
        let mut budget = ScrollbackEncodeBudget::new();
        // 可见屏 4 cells + 2 行历史 8 cells = 12 cells。
        budget.remaining_cells = 12;
        let blob = ScrollbackBlob::encode(&snapshot, &mut budget).expect("encode trimmed");
        assert!(blob.truncated_history);
        assert_eq!(budget.remaining_cells(), 0);
        let decoded = blob
            .decode(&mut ScrollbackDecodeBudget::new())
            .expect("decode trimmed");
        let history: Vec<String> = decoded.history.iter().map(line_text).collect();
        assert_eq!(history, vec!["C".to_string(), "D".to_string()]);
        assert_eq!(
            decoded.visible.iter().map(line_text).collect::<Vec<_>>(),
            vec!["V".to_string()],
            "visible screen must be preserved"
        );
        assert_eq!(decoded.truncated_history, 2);

        // 预算只够 1 行历史时保留最新 D；0 历史时 visible 仍在。
        let mut one = ScrollbackEncodeBudget::new();
        one.remaining_cells = 8;
        let blob_one = ScrollbackBlob::encode(&snapshot, &mut one).expect("one history");
        let decoded_one = blob_one
            .decode(&mut ScrollbackDecodeBudget::new())
            .expect("decode one");
        assert_eq!(
            decoded_one
                .history
                .iter()
                .map(line_text)
                .collect::<Vec<_>>(),
            vec!["D".to_string()]
        );
        assert_eq!(decoded_one.truncated_history, 3);
        assert_eq!(
            decoded_one
                .visible
                .iter()
                .map(line_text)
                .collect::<Vec<_>>(),
            vec!["V".to_string()]
        );
    }

    #[test]
    fn encode_rejects_when_session_cell_budget_cannot_fit_visible() {
        let snapshot = letter_snapshot(4, 1, &['A', 'B', 'C', 'D'], &['V']);
        // 剩余 4 cells 正好只够 visible：不写历史，预算扣到 0。
        let mut budget = ScrollbackEncodeBudget::new();
        budget.remaining_cells = 4;
        let first = ScrollbackBlob::encode(&snapshot, &mut budget).expect("visible only");
        assert_eq!(budget.remaining_cells(), 0);
        let decoded = first.decode(&mut ScrollbackDecodeBudget::new()).unwrap();
        assert!(decoded.history.is_empty());
        assert_eq!(decoded.truncated_history, 4);
        // 预算已耗尽：后续 pane 必须失败而不能再写出 visible 并继续。
        let err = ScrollbackBlob::encode(&snapshot, &mut budget).unwrap_err();
        assert!(matches!(
            err,
            ScrollbackCodecError::SessionBudgetExceeded { limit: 0, .. }
        ));
        assert_eq!(budget.remaining_cells(), 0);

        // 剩余连 visible 都放不下：直接拒绝且不把余额置零/继续。
        let mut too_tight = ScrollbackEncodeBudget::new();
        too_tight.remaining_cells = 3;
        let err = ScrollbackBlob::encode(&snapshot, &mut too_tight).unwrap_err();
        assert!(matches!(
            err,
            ScrollbackCodecError::SessionBudgetExceeded {
                limit: 3,
                requested: 4
            }
        ));
        assert_eq!(
            too_tight.remaining_cells(),
            3,
            "failed encode must not consume"
        );
    }

    #[test]
    fn malformed_leaf_scrollback_is_isolated_at_json_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let snapshot = codec_snapshot(20, 2, 3);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let good_blob = ScrollbackBlob::encode(&snapshot, &mut encode_budget).unwrap();

        let mut healthy_tree = leaf(Some("/healthy"), Some(7));
        assert!(healthy_tree.attach_scrollbacks(&[Some(good_blob.clone())]));
        let mut bad_tree = leaf(Some("/bad"), None);
        assert!(bad_tree.attach_scrollbacks(&[Some(good_blob.clone())]));
        let snap = v2(vec![
            window(
                1,
                geometry(0, 0, 800, 600),
                false,
                0,
                vec![tab("bad-pane", 0, false, bad_tree)],
            ),
            window(
                2,
                geometry(0, 0, 800, 600),
                false,
                0,
                vec![tab("healthy", 0, false, healthy_tree)],
            ),
        ]);
        save_v2_to(&path, &snap).unwrap();
        let base: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(base["windows"][0]["id"].as_u64(), Some(1));

        // 让 .bak 指向另一个可恢复布局：如果坏 leaf 触发整份回退会读到窗口 9。
        let backup_snap = v2(vec![window(
            9,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("backup", 0, false, leaf(Some("/backup"), None))],
        )]);
        std::fs::write(
            backup_path(&path),
            serde_json::to_vec(&backup_snap).unwrap(),
        )
        .unwrap();

        enum Mutation {
            RemoveData,
            WrongDataType,
            MissingCols,
            ScrollbackWrongType,
        }
        let mutations = [
            Mutation::RemoveData,
            Mutation::WrongDataType,
            Mutation::MissingCols,
            Mutation::ScrollbackWrongType,
        ];
        for mutation in mutations {
            let mut value = base.clone();
            let leaf_json = &mut value["windows"][0]["tabs"][0]["tree"];
            match mutation {
                Mutation::RemoveData => {
                    leaf_json["scrollback"]
                        .as_object_mut()
                        .unwrap()
                        .remove("data");
                }
                Mutation::WrongDataType => {
                    leaf_json["scrollback"]["data"] = serde_json::Value::from(12345u64)
                }
                Mutation::MissingCols => {
                    leaf_json["scrollback"]
                        .as_object_mut()
                        .unwrap()
                        .remove("cols");
                }
                Mutation::ScrollbackWrongType => {
                    leaf_json["scrollback"] = serde_json::Value::from("not-an-object");
                }
            }
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

            let loaded = load_v2_from(&path).expect("malformed leaf must not reject layout");
            assert_eq!(ids(&loaded), vec![1, 2], "must use primary, not .bak");
            assert_eq!(loaded.windows.len(), 2);
            assert_eq!(
                loaded.windows[0].tabs[0].tree.leaf_cwds(),
                vec![Some("/bad".to_string())],
                "bad leaf layout/cwd must survive"
            );
            assert_eq!(
                loaded.windows[0].tabs[0].tree.leaf_scrollbacks(),
                vec![None],
                "malformed leaf scrollback becomes None"
            );
            assert_eq!(
                loaded.windows[1].tabs[0].tree.leaf_scrollbacks(),
                vec![Some(good_blob.clone())],
                "healthy window scrollback must survive"
            );
            // opt-out（默认 restore_scrollback=false）同样能加载布局且不解码。
            let mut budget = ScrollbackDecodeBudget::new();
            let before = budget.remaining_bytes();
            let disabled =
                decode_leaf_scrollbacks(&loaded.windows[1].tabs[0].tree, false, &mut budget);
            assert_eq!(disabled, vec![None]);
            assert_eq!(budget.remaining_bytes(), before);
        }
    }

    fn decoded_json_len(blob: &ScrollbackBlob) -> usize {
        let compressed = base64::engine::general_purpose::STANDARD
            .decode(blob.data.as_bytes())
            .unwrap();
        let mut json = Vec::new();
        GzDecoder::new(compressed.as_slice())
            .read_to_end(&mut json)
            .unwrap();
        json.len()
    }

    #[test]
    fn decode_uses_shared_budget_across_windows_and_checks_before_decompress() {
        let snapshot_a = codec_snapshot(16, 2, 3);
        let snapshot_b = codec_snapshot(16, 2, 8);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let blob_a = ScrollbackBlob::encode(&snapshot_a, &mut encode_budget).unwrap();
        let blob_b = ScrollbackBlob::encode(&snapshot_b, &mut encode_budget).unwrap();
        let len_a = decoded_json_len(&blob_a);
        let len_b = decoded_json_len(&blob_b);
        assert!(
            len_b > 1 && len_b > len_a / 2,
            "test needs a larger second leaf"
        );

        let make_tree = |blob: ScrollbackBlob| {
            let mut tree = leaf(Some("/win"), Some(3));
            assert!(tree.attach_scrollbacks(&[Some(blob)]));
            tree
        };
        let window_a = window(
            1,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("w1", 0, false, make_tree(blob_a.clone()))],
        );
        let window_b = window(
            2,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("w2", 0, false, make_tree(blob_b.clone()))],
        );
        let multi = v2(vec![window_a, window_b]);

        // 一份 budget 服务两个窗口：只够第一份，第二份在解压前按剩余额度拒绝，
        // 既不扣成负数也不丢窗口/标签布局。
        let initial = len_a + len_b / 2;
        let mut shared = ScrollbackDecodeBudget::from_remaining_bytes(initial);
        let first = decode_leaf_scrollbacks(&multi.windows[0].tabs[0].tree, true, &mut shared);
        assert_eq!(first[0].as_ref().map(|s| s.history.len()), Some(3));
        assert_eq!(shared.remaining_bytes(), initial - len_a);
        let remaining_before = shared.remaining_bytes();
        assert!(remaining_before > 0 && remaining_before < len_b);

        let second = decode_leaf_scrollbacks(&multi.windows[1].tabs[0].tree, true, &mut shared);
        assert_eq!(second, vec![None]);
        assert_eq!(
            shared.remaining_bytes(),
            0,
            "failed over-budget decode must charge bytes actually decompressed (clamped at 0)"
        );
        assert_eq!(multi.windows[1].tabs[0].tree.leaf_cwds().len(), 1);
        assert_eq!(multi.windows[1].tabs[0].tree.leaf_scrollbacks().len(), 1);

        // 余额正好用尽：后续 leaf 直接按 0 余额拒绝，不再启动 gzip 解压 8MiB+1。
        let mut exhausted = ScrollbackDecodeBudget::from_remaining_bytes(len_a);
        assert!(blob_a.decode(&mut exhausted).is_ok());
        assert_eq!(exhausted.remaining_bytes(), 0);
        assert!(matches!(
            blob_b.decode(&mut exhausted),
            Err(ScrollbackCodecError::SessionBudgetExceeded {
                limit: 0,
                requested: 1
            })
        ));
        assert_eq!(exhausted.remaining_bytes(), 0);
        let later = decode_leaf_scrollbacks(&multi.windows[1].tabs[0].tree, true, &mut exhausted);
        assert_eq!(later, vec![None]);
    }

    #[test]
    fn repeated_hostile_leaf_decodes_charge_and_exhaust_shared_budget() {
        let huge = vec![b' '; MAX_SCROLLBACK_DECOMPRESSED_BYTES + 1];
        let hostile = ScrollbackBlob {
            codec: SCROLLBACK_CODEC.into(),
            cols: 1,
            rows: 1,
            truncated_history: false,
            data: base64::engine::general_purpose::STANDARD.encode(gzip(&huge).unwrap()),
        };
        let mut budget = ScrollbackDecodeBudget::new();
        let initial = budget.remaining_bytes();
        let mut previous = initial;
        for attempt in 0..4 {
            let error = hostile.decode(&mut budget).unwrap_err();
            let remaining = budget.remaining_bytes();
            assert!(
                remaining < previous,
                "attempt {attempt} must charge decompressed bytes: {previous} -> {remaining}"
            );
            previous = remaining;
            if attempt < 3 {
                assert!(
                    matches!(error, ScrollbackCodecError::TooLarge { .. }),
                    "attempt {attempt}: expected TooLarge, got {error:?}"
                );
            } else {
                assert!(
                    matches!(error, ScrollbackCodecError::SessionBudgetExceeded { .. }),
                    "attempt {attempt}: expected budget error, got {error:?}"
                );
                assert_eq!(remaining, 0, "hostile leaves must exhaust shared budget");
            }
        }
        // 耗尽后后续 leaf 直接拒绝，不再启动解压。
        let snapshot = codec_snapshot(8, 1, 1);
        let mut encode_budget = ScrollbackEncodeBudget::new();
        let valid = ScrollbackBlob::encode(&snapshot, &mut encode_budget).unwrap();
        assert!(matches!(
            valid.decode(&mut budget),
            Err(ScrollbackCodecError::SessionBudgetExceeded {
                limit: 0,
                requested: 1
            })
        ));
        assert_eq!(budget.remaining_bytes(), 0);

        // 解压中途损坏/截断：已经解出的前缀也必须计入预算，不能报错后白解。
        let payload = vec![b'A'; 1024 * 1024];
        let mut compressed = gzip(&payload).unwrap();
        compressed.truncate(compressed.len().saturating_sub(4));
        let broken = ScrollbackBlob {
            codec: SCROLLBACK_CODEC.into(),
            cols: 1,
            rows: 1,
            truncated_history: false,
            data: base64::engine::general_purpose::STANDARD.encode(&compressed),
        };
        let mut broken_budget = ScrollbackDecodeBudget::new();
        let before = broken_budget.remaining_bytes();
        assert!(broken.decode(&mut broken_budget).is_err());
        assert!(
            broken_budget.remaining_bytes() < before,
            "failed incomplete decompress must still charge produced bytes"
        );
    }

    #[test]
    fn oversized_primary_is_not_copied_to_backup_and_good_backup_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = v2(vec![window(
            1,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("first", 0, false, leaf(None, None))],
        )]);
        let second = v2(vec![window(
            2,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("second", 0, false, leaf(None, None))],
        )]);
        let third = v2(vec![window(
            3,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("third", 0, false, leaf(None, None))],
        )]);
        save_v2_to(&path, &first).unwrap();
        save_v2_to(&path, &second).unwrap();
        assert_eq!(load_v2_from(&path), Some(second.clone()));
        let good_backup = std::fs::read(backup_path(&path)).unwrap();
        assert_eq!(parse_snapshot(&backup_path(&path)), Some(first.clone()));

        // 稀疏超大主文件：metadata 检查必须在创建/复制备份前拒绝。
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_SESSION_FILE_BYTES as u64 + 1024 * 1024)
            .unwrap();
        drop(file);
        assert_eq!(
            load_v2_from(&path),
            Some(first.clone()),
            "oversized primary falls back to existing good .bak"
        );
        let direct_dst = dir.path().join("direct.copy");
        let err = copy_private_file(&path, &direct_dst, MAX_SESSION_FILE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(
            !direct_dst.exists(),
            "oversized source must be rejected before creating/copying backup temp"
        );

        // 保存新快照：超大主文件不会被完整复制成新 .bak，已有好 .bak 保留；
        // 主文件仍以 tmp+fsync+rename 原子更新。
        save_v2_to(&path, &third).unwrap();
        assert_eq!(load_v2_from(&path), Some(third));
        assert_eq!(std::fs::read(backup_path(&path)).unwrap(), good_backup);
        assert_eq!(parse_snapshot(&backup_path(&path)), Some(first));
        assert!(!tmp_path(&path).exists());
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".bak.") && name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no backup temp left behind: {leftovers:?}"
        );
    }

    #[test]
    fn base64_and_session_file_caps_are_checked_before_parsing_or_decoding() {
        let max_encoded = MAX_SCROLLBACK_COMPRESSED_BYTES.div_ceil(3) * 4;
        let oversized = ScrollbackBlob {
            codec: SCROLLBACK_CODEC.into(),
            cols: 1,
            rows: 1,
            truncated_history: false,
            data: "A".repeat(max_encoded + 1),
        };
        match oversized.decode(&mut ScrollbackDecodeBudget::new()) {
            Err(ScrollbackCodecError::TooLarge {
                stage,
                limit,
                actual,
            }) => {
                assert_eq!(stage, "base64");
                assert_eq!(limit, max_encoded);
                assert_eq!(actual, max_encoded + 1);
            }
            other => panic!("expected base64 TooLarge, got {other:?}"),
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        // 稀疏超大文件：metadata 超限必须在读取/分配整份文件前拒绝。
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_SESSION_FILE_BYTES as u64 + 1).unwrap();
        drop(file);
        let err = read_capped_file(&path, MAX_SESSION_FILE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(load_v2_from(&path).is_none());

        // 外层 JSON 字节数同样有硬上限（即便直接拿到内存切片也先拒绝）。
        let too_big_json = vec![b' '; MAX_SESSION_FILE_BYTES + 1];
        assert!(parse_snapshot_bytes(&too_big_json).is_none());

        // 主文件超限按损坏处理并回退上一代 .bak（备份本身仍受同一上限约束）。
        let first = v2(vec![window(
            1,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("first", 0, false, leaf(None, None))],
        )]);
        let second = v2(vec![window(
            2,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("second", 0, false, leaf(None, None))],
        )]);
        std::fs::remove_file(&path).unwrap();
        save_v2_to(&path, &first).unwrap();
        save_v2_to(&path, &second).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_SESSION_FILE_BYTES as u64 + 1).unwrap();
        drop(file);
        assert_eq!(load_v2_from(&path), Some(first));
    }

    #[cfg(unix)]
    #[test]
    fn session_files_are_owner_only_from_creation() {
        use std::os::unix::fs::PermissionsExt;
        fn mode(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let first = v2(vec![window(
            1,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("first", 0, false, leaf(None, None))],
        )]);
        // 模拟旧版遗留的 0664 主文件；下一次保存必须把它替换为 0600，且备份也为 0600。
        save_v2_to(&path, &first).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert_eq!(mode(&path), 0o664);

        let second = v2(vec![window(
            2,
            geometry(0, 0, 800, 600),
            false,
            0,
            vec![tab("second", 0, false, leaf(None, None))],
        )]);
        save_v2_to(&path, &second).unwrap();
        assert_eq!(mode(&path), 0o600, "主文件必须 0600");
        assert_eq!(mode(&backup_path(&path)), 0o600, ".bak 必须 0600");
        assert!(!tmp_path(&path).exists());

        // 临时文件创建辅助本身从创建起就是 0600（默认 umask 022 下若用 File::create 会是 0644）。
        let tmp = tmp_path(&path);
        {
            let mut file = create_private_file(&tmp).unwrap();
            file.write_all(b"secret-token").unwrap();
        }
        assert_eq!(mode(&tmp), 0o600, "临时文件必须 0600");
        // 已存在的宽权限旧临时文件也会被收紧。
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o664)).unwrap();
        drop(create_private_file(&tmp).unwrap());
        assert_eq!(mode(&tmp), 0o600, "残留临时文件也要收紧");

        // 已存在目录的权限保持不变（不 chmod 父目录）。
        let sub = dir.path().join("state");
        std::fs::create_dir(&sub).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sub_path = sub.join("session.json");
        save_v2_to(&sub_path, &first).unwrap();
        assert_eq!(mode(&sub), 0o755);
        assert_eq!(mode(&sub_path), 0o600);
    }

    #[test]
    fn future_session_version_is_still_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::write(&path, br#"{"version":4,"windows":[]}"#).unwrap();
        assert!(load_v2_from(&path).is_none());
    }
}
