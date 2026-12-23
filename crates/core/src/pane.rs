// SPDX-License-Identifier: GPL-3.0-only
//! 单 pane 的 PTY 会话与终端 actor。
//!
//! 线程模型（严格对应冻结架构）：
//!
//! ```text
//!  UI 线程 ──input(直接推入有界字节 backlog)──┐
//!  actor 线程（鼠标编码/PtyWrite 回应）───────┤
//!                                            ├──► PTY 写线程 ◄── write backlog
//!  PTY 读线程 ──data(有界64)──► actor: Term + vte::Processor + damage
//!                                       │
//!                                       ├─ wake(容量1，可合并) ──► UI 重绘
//!                                       ├─ events(有界256) ──────► 标题/bell/退出
//!                                       │    └─ event_wake(容量1) ► UI 立即 drain
//!                                       └─ pull_req/pull_resp ──► UI 主动拉帧
//! ```
//!
//! 关键点：
//! - UI 的 `input()` 永不阻塞：直接进按字节数限界的写 backlog（16 MiB），
//!   慢 shell 也只会在 backlog 满后明确丢弃并计数，不会把 UI/actor 拖死；
//! - actor 只负责解析输出与编码鼠标，不再作为键盘输入的中转站；
//! - PTY 读线程只做 `read` + 有界 `send`，无任何 UI 调用；
//! - 内容变化走容量 1 的唤醒通道，输出洪峰只会被合并，不会堆积；
//! - 语义事件另有容量 1 的唤醒：UI 收到即 drain 事件队列；400ms timer 只是
//!   兜底/周期任务，不是语义事件的主延迟路径。
//! - 帧数据由 UI 侧持有 `Box<Frame>` 往返复用，稳态零分配；`pull` 硬超时。

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::index::{Direction, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::COUNT as COLOR_COUNT;
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config as TermConfig, Osc52, Term, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::{ClearMode, Handler, Processor, Rgb};
use crossbeam_channel::{bounded, Receiver, SendTimeoutError, Sender, TrySendError};
use parking_lot::{Condvar, Mutex, RwLock};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtyPair, PtySize};
use unicode_segmentation::UnicodeSegmentation;

use crate::event::{ClipboardSelection, CoreEvent, EventSink, PaneStats, WakeSignal};
use crate::frame::{
    CellData, CursorShape, CursorState, Frame, ImageCrop, ImagePlacementMeta, InlineImage,
    LineDamage, Span,
};
use crate::iip::{IipEvent, IipFilter, IipImage};
use crate::keyboard::{KeyboardAction, KeyboardFlags, KeyboardScanner};
use crate::kitty_graphics::{
    CompositePolicy, CursorMovement, DeleteCommand, DeleteTarget, KittyCommand, KittyError,
    KittyEvent, KittyParser, PlacementCommand, SourceRect, TransmitCommand,
};
use crate::mouse::{self, MouseAction, MouseEvent};
use crate::osc::OscScanner;
use crate::palette::Palette;
use crate::recording::{Recorder, RecorderHandle, RecordingExport, RecordingStatus};
use crate::scrollback::{
    capture_scrollback_with_cells, restore_scrollback, RestoreError, RestoreReport,
    ScrollbackSnapshot, SnapshotError, MAX_SNAPSHOT_CELLS,
};
use crate::sixel::{rewrite_da1, SixelEvent, SixelFilter, SixelImage};

const READ_CHUNK: usize = 32 * 1024;
const PTY_QUEUE_CHUNKS: usize = 64;
/// 端口过滤链的硬上限：任何插件输出超过 256 KiB 都按失败处理，原样放行。
/// 与 `docs/PLUGIN_V3.md` 和 app 侧 WASM ABI 的 MAX_OUTPUT_BYTES 保持一致。
pub const MAX_OUTPUT_FILTER_BYTES: usize = 256 * 1024;
const CTRL_QUEUE: usize = 64;
const EVENT_QUEUE: usize = 256;

/// PTY 写 backlog 的硬上限：慢 shell 不读 stdin 时，最多在内存里压这么多
/// 尚未写进内核的字节；超过就丢弃新块并计数/限频日志。正常输入远小于此值。
///
/// 10 MiB 粘贴 + 后续按键也能完整落在 backlog 内，因此“慢 shell”不会立刻丢
/// 正常输入；只有持续灌入超过 16 MiB 才进入明确的丢弃策略。
const WRITE_BACKLOG_BYTES: usize = 16 * 1024 * 1024;
/// backlog 的块数上限：防止大量 1 字节按键把 VecDeque 撑爆（正常键盘远小于此）。
const WRITE_BACKLOG_CHUNKS: usize = 8192;
/// 鼠标 press 成功入队时，为对应 release 预留的字节空间。
///
/// 取所有协议下 release 编码的上界：SGR 1006 最大约 19 B，UTF-8 1005
/// 约 12 B，legacy X10 6 B；64 B 留足余量。预留不允许被普通输入占用，
/// 保证 press 入队后 release 一定能入队（除非队列已关闭）。
const MOUSE_RELEASE_RESERVE_BYTES: usize = 64;
/// 每个鼠标 press 预留的块数（release 是独立的一块）。
const MOUSE_RELEASE_RESERVE_CHUNKS: usize = 1;
/// UI 拉帧的硬超时：actor 忙/异常时返回“跳过本帧”，绝不无限等。
const PULL_TIMEOUT: Duration = Duration::from_millis(100);
/// copy/search/contents 这类同步问 actor 的调用上限；超时返回空结果而不是卡 UI。
const CTRL_REPLY_TIMEOUT: Duration = Duration::from_millis(200);
/// 快照导出/恢复可能复制上万行，给 actor 更宽裕的同步回复窗口（仍然有界）。
const SNAPSHOT_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// ctrl 通道投递上限：actor 忙时 UI 最多等这么久，超时丢弃并计数（不无限阻塞）。
const CTRL_SEND_TIMEOUT: Duration = Duration::from_millis(50);

/// 终端输出过滤器：在 PTY bytes 进入 Sixel/IIP/Kitty/vte **之前**调用。
///
/// 契约（见 `docs/PLUGIN_V3.md`）：
/// - `Some(bytes)` = 用返回的 bytes 继续解析；
/// - `None` = 过滤器不可用/失败/被禁用，core **必须原样**放行输入；
/// - 返回长度 > [`MAX_OUTPUT_FILTER_BYTES`] 也按失败处理，原样放行；
/// - 实现绝不能阻塞 UI 线程；调用发生在 pane actor 线程，UI/render 只通过
///   有界通道拉帧，不会被插件卡住。
///
/// core 不关心过滤器是 WASM、脚本还是测试闭包；插件权限/生命周期由 app 层
/// 负责。过滤 panic 被 `catch_unwind` 截获，xtervo 不会因此崩溃。
pub trait OutputFilter: Send + Sync {
    fn filter(&self, bytes: &[u8]) -> Option<Vec<u8>>;
}

/// `PaneConfig` 里的过滤器句柄。用 newtype 是为了保留 `PaneConfig: Debug`，
/// 同时不要求第三方过滤器实现 Debug。
#[derive(Clone)]
pub struct OutputFilterHandle(Arc<dyn OutputFilter>);

impl OutputFilterHandle {
    pub fn new(filter: Arc<dyn OutputFilter>) -> Self {
        Self(filter)
    }
}

impl fmt::Debug for OutputFilterHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OutputFilterHandle(..)")
    }
}

/// 搜索命中（视口坐标）。
///
/// `index`/`total` 来自 alacritty 的 `RegexSearch`/`RegexIter` 对整个
/// scrollback + 视口的扫描，**不读 UI 帧**；计数与命中在同一次 actor
/// 请求里完成，UI 不需要再拉帧/扫文本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub line: u16,
    pub start_col: u16,
    pub end_col: u16,
    /// 当前命中在全部匹配中的 1-based 序号；无命中时为 0。
    pub index: usize,
    /// scrollback + 视口内的匹配总数；无命中时为 0。
    pub total: usize,
}

/// 搜索选项：默认大小写不敏感、纯文本。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// true = 区分大小写；false = 大小写不敏感。
    pub match_case: bool,
    /// true = 把 query 当正则；false = 转义成纯文本。
    pub regex: bool,
}

/// 非阻塞滚动位置快照（actor 在输出/滚动/resize 后刷新）。
///
/// UI 线程只读原子值，绝不向 actor 发同步请求，因此即使 PTY 输出洪峰
/// 也不会因为画滚动条而卡住。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollPosition {
    /// 视口距历史底部的偏移；0 = 底部（最新内容），`history` = 顶部。
    pub offset: usize,
    /// 可回滚历史行数（不含视口内的 `rows` 行）。
    pub history: usize,
    /// 当前视口行数。
    pub rows: usize,
}

impl ScrollPosition {
    /// 历史 + 视口总行数。
    #[inline]
    pub fn total(&self) -> usize {
        self.history.saturating_add(self.rows)
    }

    /// 是否有可滚动历史；false 时 UI 不显示滚动条。
    #[inline]
    pub fn scrollable(&self) -> bool {
        self.history > 0 && self.rows > 0
    }

    /// 滚动条 thumb 在 track 中的归一化 `(top, height)`，取值 0.0..=1.0。
    ///
    /// `min_thumb` 是 thumb 的最小高度（归一化，防止长历史时 thumb 细到点不中）。
    /// 没有历史时返回 `None`。
    pub fn thumb(&self, min_thumb: f32) -> Option<(f32, f32)> {
        if !self.scrollable() {
            return None;
        }
        let total = self.total() as f32;
        let min_thumb = if min_thumb.is_finite() {
            min_thumb.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let height = (self.rows as f32 / total).max(min_thumb).min(1.0);
        let travel = (1.0 - height).max(0.0);
        // offset=history（顶部）→ top=0；offset=0（底部）→ top=travel。
        let progress = if self.history == 0 {
            1.0
        } else {
            1.0 - self.offset.min(self.history) as f32 / self.history as f32
        };
        Some((progress * travel, height))
    }

    /// 由 thumb 顶部归一化位置反推目标 offset（拖动时用）。
    pub fn offset_for_thumb_top(&self, thumb_top: f32, min_thumb: f32) -> usize {
        if self.history == 0 {
            return 0;
        }
        let Some((_, height)) = self.thumb(min_thumb) else {
            return 0;
        };
        let travel = (1.0 - height).max(0.0);
        if travel <= f32::EPSILON {
            return 0;
        }
        let top = if thumb_top.is_finite() {
            thumb_top.clamp(0.0, travel)
        } else {
            0.0
        };
        let progress = 1.0 - top / travel;
        ((progress * self.history as f32).round() as usize).min(self.history)
    }

    /// 点击/拖动 track 的归一化位置（0 = 顶部，1 = 底部）→ 目标 offset。
    ///
    /// 语义是「让 thumb 中心跟到指针」；因此点 track 两端会直接跳到顶/底。
    pub fn offset_for_track_fraction(&self, fraction: f32, min_thumb: f32) -> usize {
        if self.history == 0 {
            return 0;
        }
        let Some((_, height)) = self.thumb(min_thumb) else {
            return 0;
        };
        let travel = (1.0 - height).max(0.0);
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let top = (fraction - height * 0.5).clamp(0.0, travel);
        self.offset_for_thumb_top(top, min_thumb)
    }
}

const SCROLL_OFFSET_MASK: u64 = u32::MAX as u64;

/// 把 offset/history 打包进一个 `AtomicU64`：一次 load 就能拿到一致的一组值。
#[inline]
fn pack_scroll(offset: usize, history: usize) -> u64 {
    let offset = offset.min(u32::MAX as usize) as u64;
    let history = history.min(u32::MAX as usize) as u64;
    (history << 32) | offset
}

#[inline]
fn unpack_scroll(bits: u64) -> (usize, usize) {
    ((bits & SCROLL_OFFSET_MASK) as usize, (bits >> 32) as usize)
}

/// 终端网格尺寸（实现 alacritty 的 `Dimensions`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl GridSize {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self { cols, rows }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// PTY 写队列满/已关闭的两种结果。
///
/// `Full` 是真实背压（慢 shell 不读、backlog 到上限），必须计数并限频日志；
/// `Closed` 是 PTY 已结束，静默忽略即可，不应再刷“丢弃”。
enum PushError {
    Full,
    Closed,
}

/// PTY 写的独立有界 backlog：actor / EventListener 只做 O(1) push，永不阻塞。
///
/// 之前 actor 直接把输入 `send` 到有界(256)通道：慢 shell 不读 stdin 时
/// pty-writer 阻塞在 `write_all`，通道一满 actor 就卡住，接着 input 通道被灌满，
/// UI 线程的 `input()` 跟着无限阻塞。这里把“写不进内核”的字节留在**按字节数
/// 限界**的队列里，由 pty-writer 单独消费；生产者永不碰阻塞写。
struct WriteQueue {
    state: Mutex<WriteQueueState>,
    ready: Condvar,
}

struct WriteQueueState {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    /// 已入队、尚未 release 的鼠标 press 数；每个对应一块 release 预留。
    mouse_reservations: usize,
    closed: bool,
}

/// 在现有队列上再放 `bytes`/`chunks`，同时为 `reservations` 个鼠标
/// press 预留 release 空间后，是否仍在上限内。
///
/// 预留空间永远算进上限：普通输入不能把 release 的位置吃掉。
fn write_queue_fits(
    state: &WriteQueueState,
    bytes: usize,
    chunks: usize,
    reservations: usize,
) -> bool {
    let reserved_bytes = reservations.saturating_mul(MOUSE_RELEASE_RESERVE_BYTES);
    let reserved_chunks = reservations.saturating_mul(MOUSE_RELEASE_RESERVE_CHUNKS);
    state
        .bytes
        .saturating_add(reserved_bytes)
        .saturating_add(bytes)
        <= WRITE_BACKLOG_BYTES
        && state
            .queue
            .len()
            .saturating_add(reserved_chunks)
            .saturating_add(chunks)
            <= WRITE_BACKLOG_CHUNKS
}

impl WriteQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WriteQueueState {
                queue: VecDeque::new(),
                bytes: 0,
                mouse_reservations: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        })
    }

    /// 非阻塞入队；超过字节/块上限返回 `Full`（调用方计数+限频日志）。
    fn push(&self, bytes: Vec<u8>) -> Result<(), PushError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock();
        if state.closed {
            return Err(PushError::Closed);
        }
        if !write_queue_fits(&state, bytes.len(), 1, state.mouse_reservations) {
            return Err(PushError::Full);
        }
        state.bytes += bytes.len();
        state.queue.push_back(bytes);
        self.ready.notify_one();
        Ok(())
    }

    /// 鼠标 press：与随后的 release 一起做容量准入。
    ///
    /// 入队成功时立刻为 release 预留一块 + [`MOUSE_RELEASE_RESERVE_BYTES`]
    /// 空间；预留只由 [`Self::push_mouse_release`] /
    /// [`Self::cancel_mouse_release_reservation`] 释放。返回 `Full` 时 press
    /// 不会入队，稍后的 release 也会因为没有预留而失败——不会只进一半。
    fn push_mouse_press(&self, bytes: Vec<u8>) -> Result<(), PushError> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(PushError::Closed);
        }
        let reservations = state.mouse_reservations.saturating_add(1);
        if !write_queue_fits(&state, bytes.len(), 1, reservations) {
            return Err(PushError::Full);
        }
        if !bytes.is_empty() {
            state.bytes += bytes.len();
            state.queue.push_back(bytes);
            self.ready.notify_one();
        }
        state.mouse_reservations = reservations;
        Ok(())
    }

    /// 鼠标 release：只有对应的 press 成功入队时才消费预留并写入。
    ///
    /// `press_enqueued` 由 actor 按按键记录：press 因队列满被拒后，即使
    /// writer 随后腾出了空间，release 也必须一起丢弃，不能单独进队列
    /// 产生孤立 release。没有对应 press 的 release 同样丢弃。
    fn push_mouse_release(&self, bytes: Vec<u8>, press_enqueued: bool) -> Result<(), PushError> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(PushError::Closed);
        }
        if !press_enqueued || state.mouse_reservations == 0 {
            // press 没进队列（或预留已被取消）：release 不能单独入队。
            return Err(PushError::Full);
        }
        debug_assert!(
            bytes.len() <= MOUSE_RELEASE_RESERVE_BYTES,
            "鼠标 release 编码 {} B 超过预留 {MOUSE_RELEASE_RESERVE_BYTES} B",
            bytes.len()
        );
        // press 已入队：reserve 容量保证放得下；即使不变量被破坏也
        // 宁可略微超限，也不让应用卡在“按住”状态。
        state.mouse_reservations -= 1;
        if !bytes.is_empty() {
            state.bytes += bytes.len();
            state.queue.push_back(bytes);
            self.ready.notify_one();
        }
        Ok(())
    }

    /// 对应的 release 不会再到达（模式关闭 / ctrl 投递失败 / Read Only）：
    /// 释放一个 press 预留，避免容量被永久占住。没有预留时是空操作。
    fn cancel_mouse_release_reservation(&self) {
        let mut state = self.state.lock();
        state.mouse_reservations = state.mouse_reservations.saturating_sub(1);
    }

    /// pty-writer 消费：队列空且未关闭时在 Condvar 上等待（不占 CPU）。
    fn pop(&self) -> Option<Vec<u8>> {
        let mut state = self.state.lock();
        loop {
            if let Some(bytes) = state.queue.pop_front() {
                state.bytes -= bytes.len();
                return Some(bytes);
            }
            if state.closed {
                return None;
            }
            self.ready.wait(&mut state);
        }
    }

    fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.queue.clear();
        state.bytes = 0;
        state.mouse_reservations = 0;
        self.ready.notify_all();
    }
}

/// PTY 写 backlog 到上限时的限频计数+日志。
fn note_write_drop(stats: &PaneStats, bytes: usize) {
    let chunks = stats.write_dropped_chunks.fetch_add(1, Ordering::Relaxed) + 1;
    stats
        .write_dropped_bytes
        .fetch_add(bytes as u64, Ordering::Relaxed);
    if chunks == 1 || chunks % 64 == 0 {
        eprintln!(
            "[pty] 写 backlog 已满（{} MiB），丢弃 {bytes} bytes（累计 {chunks} 块）；慢 shell 背压"
            , WRITE_BACKLOG_BYTES / (1024 * 1024)
        );
    }
}

/// OSC 4/10/11/12 查询的格式化闭包（由 vte 给出，xterm 格式已固化在闭包里）。
type ColorReply = Arc<dyn Fn(Rgb) -> String + Sync + Send + 'static>;

/// 当前 chunk 内积压的颜色查询回包。
///
/// vte 在 `Processor::advance` 内部同步回调 Listener，这一刻 actor 还借不到
/// `Term`；先入队，等同一批字节解析完再由 actor 按 **Term 的运行时颜色**
/// （OSC 4/10/11/12 设置过的值）回包，最后回退到主题 Palette。
type PendingColors = Arc<Mutex<Vec<(usize, ColorReply)>>>;

/// 单批字节内最多缓存这么多条颜色查询，防止远端刷屏撑爆内存。
const MAX_PENDING_COLOR_REPLIES: usize = 64;

/// 事件监听器：只做「转发到有界通道」，绝不阻塞解析线程。
#[derive(Clone)]
struct Listener {
    wake: WakeSignal,
    events: EventSink,
    write_queue: Arc<WriteQueue>,
    stats: Arc<PaneStats>,
    /// Sixel 开关：开启时把 alacritty 的 Primary DA 回应加上参数 4。
    sixel: Arc<AtomicBool>,
    /// OSC 颜色查询：vte 回调时 Term 不可借，先攒起来交给 actor 回包。
    pending_colors: PendingColors,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => self.events.send(CoreEvent::Title(title)),
            Event::ResetTitle => self.events.send(CoreEvent::ResetTitle),
            // Bell 由 actor 里的 OscScanner 统一上报：alacritty 的 Event::Bell 与它
            // 会重复，且 OSC 9/777 本来就不经过 vte 的 EventListener。
            Event::CursorBlinkingChange => self.events.send(CoreEvent::CursorBlinkChange),
            Event::PtyWrite(mut text) => {
                // alacritty 固定回 `CSI ?6c`。开启 Sixel 时替换为带参数 4 的
                // Primary DA（dsh-tui 等程序据此自动选择 Sixel）；关闭时原样
                // 回 `?6c`，绝不宣告 Sixel，也不触碰二级 DA。
                if let Some(da1) = rewrite_da1(&text, self.sixel.load(Ordering::Relaxed)) {
                    text = da1;
                }
                if !text.is_empty() {
                    let len = text.len();
                    if let Err(PushError::Full) = self.write_queue.push(text.into_bytes()) {
                        note_write_drop(&self.stats, len);
                    }
                }
            }
            Event::Exit | Event::ChildExit(_) => self.events.send(CoreEvent::Exited),
            Event::Wakeup => self.wake.notify(),
            // OSC 4/10/11/12 查询：入队等 actor 用 Term 的运行时颜色回包。
            // 不能在这里直接读 Palette：`OSC 4;1;rgb:..` 设置只存在 Term.colors
            // 里，紧跟其后的查询必须看到新值（同一批字节也要成立）。
            Event::ColorRequest(index, format) => {
                let mut pending = self.pending_colors.lock();
                if pending.len() < MAX_PENDING_COLOR_REPLIES {
                    pending.push((index, format));
                }
            }
            _ => {}
        }
    }
}

/// pane 启动参数。
#[derive(Clone, Debug)]
pub struct PaneConfig {
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    /// 终端配色（内置主题或用户自定义主题都已归一化成 Palette）。
    pub palette: Palette,
    /// 输出时是否始终跟随到最底部（GNOME `scroll-on-output`）。
    ///
    /// false（默认）时用户上滚查看历史，新输出只增长历史、不抢视图；
    /// true 时每次收到输出都把视口拉回底部。
    pub scroll_on_output: bool,
    /// 启用 kitty keyboard protocol / xterm modifyOtherKeys 的解析与增强编码。
    ///
    /// false（配置 `keyboard_protocol = "off"`）时：不响应 `CSI ? u`、不统计
    /// modifyOtherKeys、UI 也只会走与旧版本完全一致的字节编码。
    pub keyboard_protocol: bool,
    /// 启用 Sixel 内联图片（解析/解码/渲染 + DA1 宣告参数 4）。
    pub sixel: bool,
    /// Sixel 图片是否跟随滚动历史（默认 true）；false 时锚定在创建时的屏幕行。
    pub sixel_scrolling: bool,
    /// 启用 iTerm2 IIP（OSC 1337 File）内联图片。关闭后不解析/解码 IIP，
    /// 已显示的 IIP 图片立即清除；不影响 Sixel。
    pub iip: bool,
    /// 可选的输出过滤器（插件 v3 WASM 热路径）。在 Sixel/IIP/Kitty/vte 之前
    /// 运行；失败/超限时 core 原样放行输入。默认 None，零额外开销。
    pub output_filter: Option<OutputFilterHandle>,
    /// 终端 cell 像素宽度：IIP 的 `width=/height=` 以 cell 为单位时换算像素。
    pub cell_width: u16,
    /// 终端 cell 像素高度：判断图片是否仍与视口相交，并换算 IIP cell 尺寸。
    pub cell_height: u16,
}

impl Default for PaneConfig {
    fn default() -> Self {
        Self {
            cols: 120,
            rows: 32,
            // 注意：alacritty 的历史缓冲是**预分配**的，直接决定空闲 RSS。
            // 2000 行 × 120 列 × 16 B ≈ 3.8 MB；10000 行则 ≈ 19 MB。
            scrollback: 2000,
            shell: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            palette: Palette::default(),
            scroll_on_output: false,
            keyboard_protocol: true,
            sixel: true,
            sixel_scrolling: true,
            iip: true,
            output_filter: None,
            cell_width: 8,
            cell_height: 16,
        }
    }
}

enum Ctrl {
    Resize {
        cols: u16,
        rows: u16,
    },
    SetTheme(Palette),
    Scroll(i32),
    /// 绝对滚动位置（0 = 底部）；滚动条点击/拖拽用。
    ScrollTo(usize),
    /// 运行时切换 scroll-on-output（设置页改动立即生效）。
    SetScrollOnOutput(bool),
    /// 运行时开关 Sixel（设置页改动立即生效）；关闭时清除已有 Sixel 图片。
    SetSixel(bool),
    /// 运行时切换 Sixel 图片是否随滚动历史移动。
    SetSixelScrolling(bool),
    /// 按全局内存预算动态调整本 pane 的 scrollback 行数。
    SetScrollback(usize),
    /// 运行时开关 iTerm2 IIP；关闭时清除已有 IIP 图片（不影响 Sixel）。
    SetIip(bool),
    /// 字号变化后更新 cell 像素尺寸（IIP cell 尺寸换算 + 图片可见性判断）。
    SetCellSize {
        width: u16,
        height: u16,
    },
    /// 按源 ID 取回不可变 RGBA（灯箱与点击命中不依赖可见缓存）。
    ImageRgba {
        source_id: u64,
        reply: Sender<Option<(u32, u32, Arc<[u8]>)>>,
    },
    SelectionStart {
        line: u16,
        col: u16,
    },
    SelectionExtend {
        line: u16,
        col: u16,
    },
    SelectionClear,
    /// 选中当前视口全部内容。
    SelectAll,
    /// 清除当前选区（复制后清除，Tabby 的行为）。
    ClearSelection,
    /// 选中视口内某一行（双击选行）。
    SelectLine(i32),
    /// 选中视口内某格所在的 Unicode 词（双击选词）。
    SelectWord {
        line: u16,
        col: u16,
    },
    /// 清屏并清回滚（终端“Clear”语义）。
    ClearScreen,
    /// 复位终端状态（RIS 语义：模式/光标/字符集/滚动区/标题栈等）。
    Reset,
    /// 复位终端状态并显式再清一次回滚缓冲（与 Reset 在 alacritty 下等价）。
    ResetAndClear,
    /// 鼠标上报：终端启用 1000/1002/1003 时转成转义序列写进 PTY。
    Mouse(MouseEvent),
    CopySelection(Sender<Option<String>>),
    Search {
        query: String,
        forward: bool,
        options: SearchOptions,
        reply: Sender<Result<Option<SearchHit>, String>>,
    },
    SearchClear,
    /// 取全部内容（回滚 + 视口），保存到文件用。
    Contents(Sender<Option<String>>),
    /// 导出有界回滚/屏幕快照（session v3 恢复用；不经过 UI 帧）。
    ///
    /// `max_cells` 是调用方从会话剩余预算中为本请求预留的 cell 上限；actor/core
    /// 按 Term 当前实际 cols/rows 计算并裁剪历史行，避免计划后 pane 变宽导致超预算分配。
    ExportScrollback {
        history_limit: usize,
        max_cells: usize,
        reply: Sender<Result<ScrollbackSnapshot, SnapshotError>>,
    },
    /// 把快照恢复到**空 Term**；必须在真实输出之前投递。
    RestoreScrollback {
        snapshot: Box<ScrollbackSnapshot>,
        reply: Sender<Result<RestoreReport, RestoreError>>,
    },
    /// UI 拉帧：请求 ID 用于丢弃“上一帧超时后才回来”的迟到响应。
    Pull {
        id: u64,
        frame: Box<Frame>,
        /// 上一帧超时/跳帧后强制整屏重取，避免迟到响应消费 damage 造成漏画。
        force_full: bool,
    },
    PtyClosed,

    Shutdown,
}

/// 读后端（PTY 或插件 transport）→ 有界队列。
///
/// 契约（ACT-052 的 seam 语义，已有单测）：
/// - `Ok(0)` = 对端关闭，退出并通知 actor `Ctrl::PtyClosed`；
/// - `Interrupted` 重试，其它错误直接收尾；
/// - 发送失败（actor 已退出）立即停止，绝不空转。
fn note_foreground_pgrp(
    fd: std::os::unix::io::RawFd,
    last_pgrp: &mut i32,
    pty_tx: &Sender<(Vec<u8>, i32)>,
) {
    let pgrp = unsafe { libc::tcgetpgrp(fd) }.max(0);
    if pgrp <= 0 || pgrp == *last_pgrp {
        return;
    }
    // 零长度 chunk 与 PTY 输出走同一条有序队列：actor 不会把“回到 shell”
    // 排到已经入队的下一个应用输出之后，也不会把旧 reset 套到新 chunk 上。
    if pty_tx.send((Vec::new(), pgrp)).is_ok() {
        *last_pgrp = pgrp;
    }
}

fn pump_reader<R: std::io::Read>(
    mut reader: R,
    pty_tx: Sender<(Vec<u8>, i32)>,
    ctrl_tx: Sender<Ctrl>,
    fg_fd: Option<std::os::unix::io::RawFd>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut buf = vec![0u8; READ_CHUNK];
    // 前台进程组快照：PTY 后端传入 master 的 dup；插件 transport 为 None。
    let mut last_pgrp = fg_fd
        .map(|fd| unsafe { libc::tcgetpgrp(fd) })
        .unwrap_or(0)
        .max(0);
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        // PTY：100ms 超时也要检查前台 pgrp。否则短命子进程退出、shell/TUI
        // 没有新输出时，“回到中间层 TUI”的切换会被漏掉，残留键盘 flags。
        if let Some(fd) = fg_fd {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
            if rc == 0 {
                note_foreground_pgrp(fd, &mut last_pgrp, &pty_tx);
                continue;
            }
            if rc < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
            }
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // 每个 chunk 带上读取时的前台 pgrp：actor 在 feed 之前更新
                // current_pgid，键盘 flags 的 owner 才能按“谁声明的”归属。
                let chunk_pgrp = fg_fd
                    .map(|fd| unsafe { libc::tcgetpgrp(fd) })
                    .unwrap_or(0)
                    .max(0);
                // 数据 chunk 的具体切换由 actor 按 chunk 携带的 pgrp 在 feed
                // 之后处理；reader 只更新 last_pgrp，避免重复/抢序。
                if chunk_pgrp > 0 {
                    last_pgrp = chunk_pgrp;
                }
                // 有界阻塞：背压回内核，绝不丢字节、绝不做 UI 工作。
                if pty_tx.send((buf[..n].to_vec(), chunk_pgrp)).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if let Some(fd) = fg_fd {
        // 只关闭本线程持有的 dup；master 本体仍归 actor。
        unsafe { libc::close(fd) };
    }
    let _ = ctrl_tx.send(Ctrl::PtyClosed);
}

/// UI 侧持有的单 pane 句柄。
pub struct PaneHandle {
    /// 与 pty-writer 共享的有界字节 backlog：键盘/粘贴直接进入，不经过 actor，
    /// 因此 actor 再慢也不会反压 UI 的输入。
    write_queue: Arc<WriteQueue>,
    ctrl_tx: Sender<Ctrl>,
    pull_rx: Receiver<(u64, Box<Frame>)>,
    events_rx: Receiver<CoreEvent>,
    exit_pending: Arc<std::sync::atomic::AtomicBool>,
    /// Drop 时置位：reader 的 100ms poll 循环看到后退出，不再无限阻塞。
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// 插件 transport 的独立关闭句柄：Drop 时直接调用以唤醒阻塞 read 的
    /// 读线程；不依赖 actor 是否还能处理 `Ctrl::Shutdown`。
    transport_shutdown: Option<crate::transport::TransportShutdown>,
    /// 语义事件唤醒（容量 1，合并）：有事件时 UI 立即 drain，400ms 仅兜底。
    events_wake_rx: Receiver<()>,
    wake_rx: Receiver<()>,
    pub stats: Arc<PaneStats>,
    /// actor 每次喂数据后刷新的模式位快照：UI 需要在**不阻塞**的前提下判断
    /// 当前是否处于鼠标上报模式（决定「转发」还是「本地选词」）。
    mode_bits: Arc<std::sync::atomic::AtomicU32>,
    /// actor 旁路扫描 `CSI > 4 ; n m` 后刷新的 xterm modifyOtherKeys 等级。
    modify_other_keys: Arc<std::sync::atomic::AtomicU8>,
    /// actor 维护的 kitty flags 快照（main/alternate screen 各自独立）。
    keyboard_flags: Arc<std::sync::atomic::AtomicU8>,
    /// 当前终端光标（行 u32 << 32 | 列），actor 每次解析后刷新；不依赖重绘。
    cursor_bits: Arc<std::sync::atomic::AtomicU64>,
    /// 滚动位置快照（打包 offset/history），见 [`PaneHandle::scroll_position`]。
    scroll: Arc<std::sync::atomic::AtomicU64>,
    /// Read Only：true 时 UI 输入/粘贴/鼠标上报都不写 PTY（选区/滚动仍走 ctrl）。
    read_only: Arc<std::sync::atomic::AtomicBool>,
    /// 会话录制器（PTY **原始输出**，TERM-015）；actor 写、UI 只调用 API 读。
    recorder: RecorderHandle,
    /// 网格行数快照（high 32 = history_size，low 32 = total_lines），诊断用。
    grid_lines: Arc<std::sync::atomic::AtomicU64>,
    /// 下一次拉帧的请求 ID（只由 UI 线程递增）。
    pull_seq: AtomicU64,
    /// 上一帧是否超时/跳帧；下一次 pull 用它强制整屏，保证不因迟到帧漏画。
    pull_needs_full: AtomicBool,
    /// PTY 子进程；插件 transport 没有子进程（`None`）。
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    #[allow(dead_code)]
    threads: Vec<JoinHandle<()>>,
    pub grid: GridSize,
    exited: bool,
}

fn send_ctrl_channel(ctrl_tx: &Sender<Ctrl>, stats: &Arc<PaneStats>, ctrl: Ctrl) -> bool {
    match ctrl_tx.send_timeout(ctrl, CTRL_SEND_TIMEOUT) {
        Ok(()) => true,
        Err(SendTimeoutError::Timeout(_)) | Err(SendTimeoutError::Disconnected(_)) => {
            let n = stats.ctrl_send_timeouts.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n % 128 == 0 {
                eprintln!(
                    "[pty] ctrl 队列投递超时（{}ms，累计 {} 次）；UI 不阻塞",
                    CTRL_SEND_TIMEOUT.as_millis(),
                    n
                );
            }
            false
        }
    }
}

/// 不持有 `PaneHandle` 所有权的可克隆导出句柄。
///
/// 只保留 actor 的 control sender 与统计原子量，`Send + Clone`，供手动
/// Restart Session 把 scrollback 导出/编码移到后台线程，避免 UI 线程逐个
/// pane 等 actor 回复（2s/个）或同步 gzip。导出本身仍是只读请求，不消费帧
/// damage；actor 不可用/超时按既有 [`SnapshotError::PaneUnavailable`] 处理。
#[derive(Clone)]
pub struct ScrollbackExportHandle {
    ctrl_tx: Sender<Ctrl>,
    stats: Arc<PaneStats>,
}

impl ScrollbackExportHandle {
    /// 导出该 pane 的有界滚动/屏幕快照（最多等 actor 2s；超时返回错误）。
    ///
    /// 兼容旧调用：使用 core 自身的 [`MAX_SNAPSHOT_CELLS`] 作为 cell 上限。
    pub fn export_scrollback(
        &self,
        history_limit: usize,
    ) -> Result<ScrollbackSnapshot, SnapshotError> {
        self.export_scrollback_with_cells(history_limit, MAX_SNAPSHOT_CELLS)
    }

    /// 导出该 pane 的有界滚动/屏幕快照，并按请求携带的会话 cell 预算
    /// `max_cells` 在 actor 当前实际尺寸上裁剪历史（最多等 actor 2s）。
    pub fn export_scrollback_with_cells(
        &self,
        history_limit: usize,
        max_cells: usize,
    ) -> Result<ScrollbackSnapshot, SnapshotError> {
        self.export_scrollback_with_cells_timeout(history_limit, max_cells, SNAPSHOT_REPLY_TIMEOUT)
    }

    /// 同 [`Self::export_scrollback_with_cells`]，但允许调用方指定等待 actor
    /// 回复的切片上限（批量捕获时单个慢 pane 不能吃掉整批等待预算）。
    ///
    /// 超时只放弃等待，actor 可能仍在后台按请求的 `max_cells` 构造快照；
    /// 调用方不得复用该请求的预算预留。
    pub fn export_scrollback_with_cells_timeout(
        &self,
        history_limit: usize,
        max_cells: usize,
        timeout: Duration,
    ) -> Result<ScrollbackSnapshot, SnapshotError> {
        if timeout.is_zero() {
            return Err(SnapshotError::PaneUnavailable);
        }
        let started = Instant::now();
        let (tx, rx) = bounded(1);
        if !send_ctrl_channel(
            &self.ctrl_tx,
            &self.stats,
            Ctrl::ExportScrollback {
                history_limit,
                max_cells,
                reply: tx,
            },
        ) {
            return Err(SnapshotError::PaneUnavailable);
        }
        // timeout 是整个调用的上限（包括 ctrl 队列投递等待），保证调用方
        // 的调度切片不会被 send_ctrl_channel 的阻塞额外拉长。
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            self.stats
                .ctrl_reply_timeouts
                .fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "[pty] export_scrollback 回复超时（{}ms）",
                timeout.as_millis()
            );
            return Err(SnapshotError::PaneUnavailable);
        }
        match rx.recv_timeout(remaining) {
            Ok(result) => result,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[pty] export_scrollback 回复超时（{}ms）",
                    timeout.as_millis()
                );
                Err(SnapshotError::PaneUnavailable)
            }
        }
    }
}

impl PaneHandle {
    /// 取得可跨线程克隆的导出句柄（Restart Session 后台捕获用）。
    pub fn export_handle(&self) -> ScrollbackExportHandle {
        ScrollbackExportHandle {
            ctrl_tx: self.ctrl_tx.clone(),
            stats: self.stats.clone(),
        }
    }

    /// 后端进程 pid；插件 transport 没有子进程，返回 `None`。
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|child| child.process_id())
    }

    /// 送键盘输入。**永不阻塞 UI**：直接进 16 MiB 有界写 backlog；只有 backlog
    /// 满（极端慢 shell 持续不读）才丢弃新块并计数/限频日志。
    ///
    /// 正常按键/粘贴（单次 10 MiB 也只是一个队列块）不会丢。顺序保证：同一
    /// 调用成块入队，跨调用按 UI 调用顺序 FIFO；保留下来的块顺序不乱。
    /// Read Only 时直接丢弃，连队列都不进。
    pub fn input(&self, bytes: &[u8]) {
        if self.read_only() {
            return;
        }
        self.enqueue_input(bytes);
    }

    /// 入队一帧输入；返回 false = backlog 满（已计数）或 PTY 已关闭。
    fn enqueue_input(&self, bytes: &[u8]) -> bool {
        match self.write_queue.push(bytes.to_vec()) {
            Ok(()) => true,
            Err(PushError::Full) => {
                note_write_drop(&self.stats, bytes.len());
                false
            }
            Err(PushError::Closed) => false,
        }
    }

    /// 非阻塞输入（满则返回 false），供高频粘贴等场景降级。
    pub fn try_input(&self, bytes: &[u8]) -> bool {
        if self.read_only() {
            return false;
        }
        self.enqueue_input(bytes)
    }

    /// 控制消息投递：最多等 [`CTRL_SEND_TIMEOUT`]，actor 忙/退出时丢弃并计数。
    ///
    /// 返回 false = 未投递。调用方对 copy/search/contents 直接走“超时=空结果”
    /// 分支；滚动/选区等高频操作也可以安全丢弃（下一次事件会覆盖状态）。
    fn send_ctrl(&self, ctrl: Ctrl) -> bool {
        send_ctrl_channel(&self.ctrl_tx, &self.stats, ctrl)
    }

    /// 切换 Read Only。actor 侧也会检查同一个原子标志，已入队但未写的输入同样丢弃。
    pub fn set_read_only(&self, on: bool) {
        self.read_only
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// 当前是否 Read Only（无锁）。
    pub fn read_only(&self) -> bool {
        self.read_only.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 开始会话录制（TERM-015）：清空上一段 buffer，此后 actor 收到的 PTY
    /// **原始输出字节**（含转义序列/图片协议）持续累积到上限。
    ///
    /// 与 [`Self::contents`]（一次性文本快照）不同：录制是 pane 级、跨时间的；
    /// 状态与 buffer 都在 core，UI/插件只读 [`Self::recording_status`]。
    pub fn start_recording(&self) -> RecordingStatus {
        self.recorder.start()
    }

    /// 停止录制；已录 buffer 保留，可稍后 [`Self::export_recording`]。
    pub fn stop_recording(&self) -> RecordingStatus {
        self.recorder.stop()
    }

    /// 当前录制状态快照（是否录制/字节数/起止时间/超限丢弃数）。
    pub fn recording_status(&self) -> RecordingStatus {
        self.recorder.status()
    }

    /// 导出录制 buffer 到文件（字节原样写盘）。录制中导出是快照语义，
    /// 不停止录制；文件父目录必须已存在。
    pub fn export_recording(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> std::io::Result<RecordingExport> {
        self.recorder.export(path.as_ref())
    }

    /// 当前录制 buffer 的克隆（给 MCP/诊断上报用，不改变录制状态）。
    pub fn recording_snapshot(&self) -> Vec<u8> {
        self.recorder.snapshot()
    }

    /// 诊断用：`(history_size, total_lines)`（当前网格；备用屏只含可见行）。
    pub fn grid_lines(&self) -> (usize, usize) {
        let v = self.grid_lines.load(std::sync::atomic::Ordering::Relaxed);
        ((v >> 32) as usize, (v & 0xffff_ffff) as usize)
    }

    /// 滚轮回滚：正数向上翻历史。
    pub fn scroll(&self, lines: i32) {
        self.send_ctrl(Ctrl::Scroll(lines));
    }

    /// 绝对滚动位置（0 = 底部/最新，`history` = 顶部/最旧）。
    ///
    /// 异步：发送后由 actor 在下一轮处理；UI 通过 [`Self::scroll_position`]
    /// 读取新位置并在唤醒后重绘。
    pub fn scroll_to(&self, offset: usize) {
        self.send_ctrl(Ctrl::ScrollTo(offset));
    }

    /// 回到底部（最新内容）；`scroll_on_keystroke` 的按键路径使用。
    ///
    /// 与 [`Self::scroll_to`] 一样只投递异步消息，不阻塞 UI；是否已经在底部
    /// 由调用方读 [`Self::scroll_position`] 判断。
    pub fn scroll_to_bottom(&self) {
        self.send_ctrl(Ctrl::ScrollTo(0));
    }

    /// 运行时切换「输出即回底」策略（异步投递，不阻塞 UI）。
    pub fn set_scroll_on_output(&self, enabled: bool) {
        self.send_ctrl(Ctrl::SetScrollOnOutput(enabled));
    }

    /// 运行时开关 Sixel（异步）。关闭后 actor 不再解码/渲染图片，并清除已有图；
    /// 同时 Listener 的 DA1 回应不再包含参数 4。
    pub fn set_sixel(&self, enabled: bool) {
        self.send_ctrl(Ctrl::SetSixel(enabled));
    }

    /// 运行时切换 Sixel 图片是否跟随滚动历史（异步）。
    pub fn set_sixel_scrolling(&self, scrolling: bool) {
        self.send_ctrl(Ctrl::SetSixelScrolling(scrolling));
    }

    /// 按全局预算动态调整 scrollback 行数（只缩容时立即释放旧行；扩容不恢复已丢历史）。
    pub fn set_scrollback(&self, lines: usize) {
        self.send_ctrl(Ctrl::SetScrollback(lines));
    }

    /// 运行时开关 iTerm2 IIP（异步）。关闭后 actor 不再解码 IIP，并清除
    /// 已有 IIP 图片；Sixel 图片与 DA1 宣告不受影响。
    pub fn set_iip(&self, enabled: bool) {
        self.send_ctrl(Ctrl::SetIip(enabled));
    }

    /// 字号变化后同步 cell 像素尺寸（异步）。IIP 的 cell 宽高换算与图片
    /// 可见性判断都依赖它；不影响已经解码图片的像素尺寸。
    pub fn set_cell_size(&self, width: u16, height: u16) {
        self.send_ctrl(Ctrl::SetCellSize { width, height });
    }

    /// 非阻塞滚动位置查询：只读 actor 维护的原子快照。
    ///
    /// `rows` 取 UI 侧已同步的网格行数，`offset/history` 来自同一份打包值，
    /// 不会出现「新 history 配旧 offset」的撕裂。
    pub fn scroll_position(&self) -> ScrollPosition {
        let (offset, history) =
            unpack_scroll(self.scroll.load(std::sync::atomic::Ordering::Relaxed));
        ScrollPosition {
            offset,
            history,
            rows: self.grid.rows,
        }
    }

    /// 当前终端模式位（actor 刷新，无阻塞）。
    pub fn mode(&self) -> TermMode {
        TermMode::from_bits_truncate(self.mode_bits.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// 当前终端光标 (行, 列)，不阻塞；actor 刷新。
    pub fn cursor_pos(&self) -> (u16, u16) {
        let bits = self.cursor_bits.load(std::sync::atomic::Ordering::Relaxed);
        ((bits >> 32) as u16, bits as u16)
    }

    /// 终端是否要求接收鼠标事件（1000/1002/1003）。
    /// Read Only 时返回 false：鼠标点击改为本地选区/滚动，不写 PTY。
    pub fn wants_mouse(&self) -> bool {
        !self.read_only() && mouse::reporting(self.mode())
    }

    /// 是否要求上报「无按键悬停」（1003）。Read Only 时不上报。
    pub fn wants_motion(&self) -> bool {
        !self.read_only() && self.mode().contains(TermMode::MOUSE_MOTION)
    }

    /// 是否启用 DECSET 1004 focus in/out 上报。
    pub fn wants_focus(&self) -> bool {
        self.mode().contains(TermMode::FOCUS_IN_OUT)
    }

    /// 向 PTY 发送 focus in/out（仅当应用启用了 1004）。
    pub fn focus_event(&self, focused: bool) {
        if self.wants_focus() {
            self.input(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// 是否启用了 kitty keyboard protocol 的 CSI-u 编码。
    pub fn wants_kitty_keyboard(&self) -> bool {
        self.keyboard_flags().intersects(
            KeyboardFlags::DISAMBIGUATE_ESC_CODES | KeyboardFlags::REPORT_ALL_KEYS_AS_ESC,
        )
    }

    /// 当前 kitty progressive enhancement flags（无锁快照）。
    ///
    /// 只包含本终端实际实现的 5 个 bit；由 actor 的 [`KeyboardScanner`] 维护，
    /// 包含 main/alternate screen 各自的 set/push/pop 状态。
    pub fn keyboard_flags(&self) -> KeyboardFlags {
        KeyboardFlags::from_bits_truncate(self.keyboard_flags.load(Ordering::Relaxed))
    }

    /// 当前 xterm modifyOtherKeys 等级（0 = 关闭，1/2/3）。
    ///
    /// 由 actor 旁路扫描 `CSI > 4 ; n m` 维护；配置
    /// `keyboard_protocol = "off"` 时恒为 0。
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys.load(Ordering::Relaxed)
    }

    /// 上报一次鼠标事件。未启用鼠标模式 / Read Only 的 pane 自动忽略。
    pub fn mouse(&self, ev: MouseEvent) {
        if self.read_only() {
            // 拖拽中切到 Read Only：release 不会再投递，释放 press 预留，
            // 避免写队列容量被永久占住。
            if ev.action == MouseAction::Release {
                self.write_queue.cancel_mouse_release_reservation();
            }
            return;
        }
        if !self.send_ctrl(Ctrl::Mouse(ev)) && ev.action == MouseAction::Release {
            // ctrl 投递失败（actor 忙/退出）：release 永远不会到 actor，
            // 主动释放 press 预留。
            self.write_queue.cancel_mouse_release_reservation();
        }
    }

    /// 回写 OSC 52 查询结果（`OSC 52;Pc;<base64> ST`）到 PTY。
    ///
    /// app 收到 [`CoreEvent::Clipboard`] 的 `Load` 后调用；文本由 core 统一编码，
    /// 避免 UI 层再拼一遍控制序列。
    pub fn clipboard_reply(&self, selection: ClipboardSelection, text: &str) {
        let reply = crate::osc::clipboard_reply(selection, text);
        self.input(&reply);
    }

    /// 鼠标按下：在视口坐标 (line, col) 开始选区。
    pub fn selection_start(&self, line: u16, col: u16) {
        self.send_ctrl(Ctrl::SelectionStart { line, col });
    }

    pub fn selection_extend(&self, line: u16, col: u16) {
        self.send_ctrl(Ctrl::SelectionExtend { line, col });
    }

    pub fn selection_clear(&self) {
        self.send_ctrl(Ctrl::SelectionClear);
    }

    /// 清除选区。
    pub fn clear_selection(&self) {
        self.send_ctrl(Ctrl::ClearSelection);
    }

    /// 选中当前视口（不含回滚历史）。
    pub fn select_all(&self) {
        self.send_ctrl(Ctrl::SelectAll);
    }

    /// 选中视口内第 `line` 行（双击选行；`line` 是视口坐标，0 = 顶行）。
    pub fn select_line(&self, line: i32) {
        self.send_ctrl(Ctrl::SelectLine(line));
    }

    /// 选中视口内 (line, col) 所在的 Unicode 词（双击选词）。
    ///
    /// 词边界按 UAX#29（`unicode-segmentation`）在整行文本上计算，宽字符/
    /// 零宽组合字符按一个 cell 簇处理；空白处双击清空选区。
    pub fn select_word(&self, line: u16, col: u16) {
        self.send_ctrl(Ctrl::SelectWord { line, col });
    }

    /// 清屏 + 清回滚；下一次拉帧强制整屏。
    pub fn clear_screen(&self) {
        self.send_ctrl(Ctrl::ClearScreen);
    }

    /// 复位终端状态（等同 RIS）：清屏、清回滚、重置模式/光标/字符集/滚动区等。
    ///
    /// alacritty 0.26 的 `Handler::reset_state()` 会同时清空回滚历史，因此本方法
    /// 与 [`Self::reset_and_clear`] 在当前上游版本等价；保留两个入口是为了菜单/
    /// 命令语义与未来上游 API 对齐。
    pub fn reset(&self) {
        self.send_ctrl(Ctrl::Reset);
    }

    /// 复位并清空回滚缓冲（显式语义；当前与 [`Self::reset`] 等价）。
    pub fn reset_and_clear(&self) {
        self.send_ctrl(Ctrl::ResetAndClear);
    }

    /// 取当前选区文本（最多等 actor 200ms；超时返回 None，不阻塞 UI）。
    pub fn copy_selection(&self) -> Option<String> {
        let (tx, rx) = bounded(1);
        if !self.send_ctrl(Ctrl::CopySelection(tx)) {
            return None;
        }
        match rx.recv_timeout(CTRL_REPLY_TIMEOUT) {
            Ok(text) => text,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[pty] copy_selection 回复超时（{}ms），本次跳过",
                    CTRL_REPLY_TIMEOUT.as_millis()
                );
                None
            }
        }
    }

    /// 按源 ID 取不可变 RGBA。UI 的可见纹理缓存淘汰不影响点击/灯箱；
    /// actor 忙/超时返回 None，不阻塞 UI。
    pub fn image_rgba(&self, source_id: u64) -> Option<(u32, u32, Arc<[u8]>)> {
        let (tx, rx) = bounded(1);
        if !self.send_ctrl(Ctrl::ImageRgba {
            source_id,
            reply: tx,
        }) {
            return None;
        }
        match rx.recv_timeout(CTRL_REPLY_TIMEOUT) {
            Ok(value) => value,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// 清除搜索高亮。
    pub fn search_clear(&self) {
        self.send_ctrl(Ctrl::SearchClear);
    }

    /// 搜索下一个/上一个命中；命中会滚动到可见并返回视口内高亮区间。
    ///
    /// 兼容旧调用：纯文本、大小写不敏感；非法正则返回 `Err` 请用
    /// [`Self::search_with`]。
    pub fn search(&self, query: &str, forward: bool) -> Option<SearchHit> {
        self.search_with(query, forward, SearchOptions::default())
            .ok()
            .flatten()
    }

    /// 带选项搜索；非法 regex 返回可展示的错误字符串（不 panic）。
    pub fn search_with(
        &self,
        query: &str,
        forward: bool,
        options: SearchOptions,
    ) -> Result<Option<SearchHit>, String> {
        let (tx, rx) = bounded(1);
        if !self.send_ctrl(Ctrl::Search {
            query: query.to_string(),
            forward,
            options,
            reply: tx,
        }) {
            return Ok(None);
        }
        match rx.recv_timeout(CTRL_REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[pty] search 回复超时（{}ms），本次无结果",
                    CTRL_REPLY_TIMEOUT.as_millis()
                );
                Ok(None)
            }
        }
    }

    /// 取回滚 + 视口全部文本（最多等 actor 200ms；超时返回 None）。
    pub fn contents(&self) -> Option<String> {
        let (tx, rx) = bounded(1);
        if !self.send_ctrl(Ctrl::Contents(tx)) {
            return None;
        }
        match rx.recv_timeout(CTRL_REPLY_TIMEOUT) {
            Ok(text) => text,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[pty] contents 回复超时（{}ms），本次跳过",
                    CTRL_REPLY_TIMEOUT.as_millis()
                );
                None
            }
        }
    }

    /// 导出回滚 + 可见屏的有界快照（最多等 actor 2s；超时返回错误）。
    ///
    /// `history_limit` 只限制历史行；可见屏始终完整。硬上限见
    /// [`crate::scrollback::MAX_SNAPSHOT_HISTORY_LIMIT`] /
    /// [`crate::scrollback::MAX_SNAPSHOT_CELLS`]。
    pub fn export_scrollback(
        &self,
        history_limit: usize,
    ) -> Result<ScrollbackSnapshot, SnapshotError> {
        self.export_handle().export_scrollback(history_limit)
    }

    /// 同 [`Self::export_scrollback`]，但携带会话 cell 预算 `max_cells`；
    /// actor/core 会按 Term 当前实际 cols/rows 裁剪历史，确保快照 cell 数
    /// 不超过 `max_cells`（可见屏本身放不下时返回
    /// [`SnapshotError::CellBudgetExceeded`]）。
    pub fn export_scrollback_with_cells(
        &self,
        history_limit: usize,
        max_cells: usize,
    ) -> Result<ScrollbackSnapshot, SnapshotError> {
        self.export_handle()
            .export_scrollback_with_cells(history_limit, max_cells)
    }

    /// 把快照恢复到 pane 的**空** `Term`，返回截断/损坏单元格统计。
    ///
    /// **顺序契约**：必须在 shell/transport 产生任何真实输出之前调用。
    /// actor 会校验 Term 仍然全新；已有输出时返回
    /// [`RestoreError::TermNotEmpty`] 且不覆盖现有内容。本地 PTY spawn 后 shell
    /// 可能立刻输出 prompt，因此 session v3 接线时需要“暂停后端输出 → restore →
    /// 放行输出”的顺序（或先构造空 Term 再启动后端）。
    pub fn restore_scrollback(
        &self,
        snapshot: ScrollbackSnapshot,
    ) -> Result<RestoreReport, RestoreError> {
        let (tx, rx) = bounded(1);
        if !self.send_ctrl(Ctrl::RestoreScrollback {
            snapshot: Box::new(snapshot),
            reply: tx,
        }) {
            return Err(RestoreError::PaneUnavailable);
        }
        match rx.recv_timeout(SNAPSHOT_REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.stats
                    .ctrl_reply_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[pty] restore_scrollback 回复超时（{}ms）",
                    SNAPSHOT_REPLY_TIMEOUT.as_millis()
                );
                Err(RestoreError::PaneUnavailable)
            }
        }
    }

    /// 切换配色：actor 侧置 full damage，下一次拉帧整屏重取。
    pub fn set_theme(&self, palette: Palette) {
        self.send_ctrl(Ctrl::SetTheme(palette));
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.grid = GridSize::new(cols as usize, rows as usize);
        self.send_ctrl(Ctrl::Resize { cols, rows });
    }

    /// 主动拉取一帧：把旧缓冲送进去，拿回填充后的同一块内存。
    ///
    /// 最多等 [`PULL_TIMEOUT`]；actor 忙/异常时返回空帧并标记 [`Frame::skipped`]，
    /// 由 app 跳过本帧重绘（旧画面留在屏幕上）。下一次 pull 强制整屏，
    /// 迟到响应消费掉的 damage 不会导致漏画。UI 线程永不无限等 PTY。
    pub fn pull(&self, frame: Box<Frame>) -> Box<Frame> {
        let id = self.pull_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let force_full = self.pull_needs_full.swap(false, Ordering::SeqCst);
        if !self.send_ctrl(Ctrl::Pull {
            id,
            frame,
            force_full,
        }) {
            // actor 已退出/ctrl 队列堵住：返回跳过帧，UI 不阻塞。
            // 这次 full 请求没有送达，必须把“下一次全量”重新置位；否则 app
            // 会把 skipped 空帧当作下一帧的增量基底，恢复后只重绘 damage 行。
            self.pull_needs_full.store(true, Ordering::SeqCst);
            self.stats.pull_timeouts.fetch_add(1, Ordering::Relaxed);
            return self.skipped_frame();
        }

        let deadline = Instant::now() + PULL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.pull_rx.recv_timeout(remaining) {
                Ok((rid, mut filled)) => {
                    if rid == id {
                        filled.skipped = false;
                        return filled;
                    }
                    // 上一帧超时后才回来的响应：丢弃，它的 damage 由 force_full 补回。
                    self.stats
                        .pull_stale_responses
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => break,
            }
        }

        self.pull_needs_full.store(true, Ordering::SeqCst);
        let timeouts = self.stats.pull_timeouts.fetch_add(1, Ordering::Relaxed) + 1;
        self.stats
            .pull_skipped_frames
            .fetch_add(1, Ordering::Relaxed);
        if timeouts == 1 || timeouts % 128 == 0 {
            eprintln!(
                "[pty] 拉帧超时 {}ms，跳过本帧（累计 {} 次）；UI 不阻塞",
                PULL_TIMEOUT.as_millis(),
                timeouts
            );
        }
        self.skipped_frame()
    }

    /// 超时/actor 退出时交给 UI 的占位帧：`skipped = true`，app 不应重绘。
    fn skipped_frame(&self) -> Box<Frame> {
        let mut empty = Box::new(Frame::new(self.grid.cols, self.grid.rows));
        empty.skipped = true;
        empty.full = true;
        // 帧内容不可用，但模式位是 UI 的异步快照：保留它，避免 skip 期间
        // 粘贴误判 bracketed paste 等模式。
        empty.mode = self.mode_bits.load(Ordering::Relaxed);
        empty
    }

    /// 测试/诊断：下一次 pull 是否已要求全量（送帧失败或超时后应为 true）。
    #[doc(hidden)]
    pub fn pull_needs_full_pending(&self) -> bool {
        self.pull_needs_full.load(Ordering::SeqCst)
    }

    pub fn new_frame(&self) -> Box<Frame> {
        Box::new(Frame::new(self.grid.cols, self.grid.rows))
    }

    pub fn try_event(&self) -> Option<CoreEvent> {
        if self.exit_pending.swap(false, Ordering::SeqCst) {
            return Some(CoreEvent::Exited);
        }
        self.events_rx.try_recv().ok()
    }

    pub fn drain_events(&self, out: &mut Vec<CoreEvent>) {
        while let Ok(ev) = self.events_rx.try_recv() {
            out.push(ev);
        }
        if self.exit_pending.swap(false, Ordering::SeqCst) {
            out.push(CoreEvent::Exited);
        }
    }

    /// 等待终端内容变化（阻塞）。用于把 core 唤醒桥接到 UI 事件循环。
    pub fn wait_wake(&self) {
        let _ = self.wake_rx.recv();
    }

    pub fn try_wake(&self) -> bool {
        self.wake_rx.try_recv().is_ok()
    }

    /// 唤醒通道的克隆，供桥接线程持有。
    pub fn wake_receiver(&self) -> Receiver<()> {
        self.wake_rx.clone()
    }

    /// 语义事件唤醒通道的克隆。
    ///
    /// 与 [`Self::wake_receiver`] 分开：内容变化走拉帧 + 重绘，标题/Bell/OSC52
    /// 等语义事件走 UI 事件处理，两者不互相冒充。容量 1，洪峰只合并通知。
    pub fn event_wake_receiver(&self) -> Receiver<()> {
        self.events_wake_rx.clone()
    }

    pub fn is_exited(&self) -> bool {
        self.exited
    }

    /// 子进程退出码/信号（非阻塞）。进程仍在运行/无法取到返回 `None`。
    ///
    /// `Exited` 事件只表示 PTY 关闭，UI 需要退出状态给用户看（SSH 断线时
    /// 常见 255）；这里直接 `try_wait` 拿 OS 状态，不阻塞事件循环。
    pub fn try_exit_code(&mut self) -> Option<(u32, Option<String>)> {
        // 插件 transport 没有子进程：连接关闭只走 CoreEvent::Exited，
        // 具体退出原因由插件自己的事件上报。
        let Some(child) = self.child.as_mut() else {
            return None;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.exited = true;
                Some((status.exit_code(), status.signal().map(str::to_string)))
            }
            _ => None,
        }
    }

    pub fn kill(&mut self) {
        self.shutdown_transport();
        self.send_ctrl(Ctrl::Shutdown);
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
    }

    /// 直接关闭插件 transport，唤醒阻塞在读上的 reader 线程。
    ///
    /// 不经过 actor：actor 忙/ctrl 队列满时 `Ctrl::Shutdown` 可能投递失败，
    /// 而阻塞在 socket `read` 的线程只能靠底层 shutdown 退出。
    fn shutdown_transport(&mut self) {
        if let Some(shutdown) = self.transport_shutdown.take() {
            shutdown.shutdown();
        }
    }
}

impl Drop for PaneHandle {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.shutdown_transport();
        self.send_ctrl(Ctrl::Shutdown);
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
    }
}

/// pane 的字节后端。
///
/// `Pty` 是唯一的产品路径（行为与接线前逐字一致）；`Plugin` 接收插件宿主
/// 提供的任意字节通道，让 SSH/Serial/Telnet 插件不需要改 core 的解析路径。
pub enum Backend {
    Pty,
    Plugin(Box<dyn crate::transport::PaneTransport>),
}

/// 启动一个 pane：PTY + shell + 专属 actor 线程。
///
/// 等价于 `spawn_with_transport(config, Backend::Pty)`，现有调用点行为不变。
pub fn spawn(config: PaneConfig) -> std::io::Result<PaneHandle> {
    spawn_with_transport(config, Backend::Pty)
}

/// 启动本地 PTY pane，并在后端输出进入 `Term` **之前**恢复一份滚动快照。
///
/// 顺序契约：后端进程/连接可以先建立，但读线程在恢复完成前不启动，因此
/// shell prompt / 首批输出只会停留在内核 PTY 缓冲里，不可能抢在恢复前写进
/// `Term`（不会出现 [`RestoreError::TermNotEmpty`]）。恢复失败只记日志并回退
/// 空屏，pane 仍按普通 shell 启动；session 层据此保证“历史丢了但布局还能用”。
pub fn spawn_with_scrollback(
    config: PaneConfig,
    snapshot: ScrollbackSnapshot,
) -> std::io::Result<PaneHandle> {
    spawn_inner(config, Backend::Pty, Some(snapshot))
}

/// 用指定后端启动 pane。
///
/// `Backend::Pty` 走原来的 openpty/shell 路径；`Backend::Plugin` 只替换字节
/// 通道，后面的有界队列、[`pump_reader`]、writer backlog 与 actor 完全共用。
/// EOF 统一由 [`pump_reader`] 发 `Ctrl::PtyClosed`；插件通道没有子进程，
/// [`PaneHandle::try_exit_code`] 返回 `None`（退出状态由连接插件自己上报）。
pub fn spawn_with_transport(config: PaneConfig, backend: Backend) -> std::io::Result<PaneHandle> {
    spawn_inner(config, backend, None)
}

/// [`spawn_with_transport`] 的快照预载版本；集成测试用它验证“恢复先于输出”。
pub fn spawn_with_transport_and_scrollback(
    config: PaneConfig,
    backend: Backend,
    snapshot: ScrollbackSnapshot,
) -> std::io::Result<PaneHandle> {
    spawn_inner(config, backend, Some(snapshot))
}

fn spawn_inner(
    config: PaneConfig,
    backend: Backend,
    restore: Option<ScrollbackSnapshot>,
) -> std::io::Result<PaneHandle> {
    let size = GridSize::new(config.cols as usize, config.rows as usize);

    // 读端/写端/控制半边在两种后端下类型一致，后面的通道与 actor 代码完全共用。
    // 插件额外保存 halves.shutdown：PaneHandle::drop 直接调用它唤醒阻塞读，
    // 不依赖 actor 是否还能处理 Ctrl::Shutdown。
    let (reader, mut writer, child, control, transport_shutdown) = match backend {
        Backend::Pty => {
            let (reader, writer, child, master) = spawn_pty_io(&config)?;
            (
                reader,
                writer,
                Some(child),
                BackendControl::Pty { master },
                None,
            )
        }
        Backend::Plugin(transport) => {
            let halves = transport.into_halves()?;
            (
                halves.reader,
                halves.writer,
                None,
                BackendControl::Plugin(halves.control),
                Some(halves.shutdown),
            )
        }
    };

    // PTY 直接子进程是 session leader，其 pid 即 shell 的进程组 id；
    // 前台 pgrp 回到它表示子命令结束。插件 transport 没有子进程，保持 0。
    let shell_pgid = child
        .as_ref()
        .and_then(|c| c.process_id())
        .map(|pid| pid as i32)
        .unwrap_or(0);

    // ---- 有界通道 ----
    let (pty_tx, pty_rx) = bounded::<(Vec<u8>, i32)>(PTY_QUEUE_CHUNKS);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (ctrl_tx, ctrl_rx) = bounded::<Ctrl>(CTRL_QUEUE);
    let (pull_tx, pull_rx) = bounded::<(u64, Box<Frame>)>(1);
    let (events_sink, events_rx, events_wake_rx) = EventSink::new_with_wake(EVENT_QUEUE);
    let exit_pending = events_sink.exit_pending_handle();
    let (wake_signal, wake_rx) = WakeSignal::new();

    let stats = Arc::new(PaneStats::default());
    let write_queue = WriteQueue::new();

    let shared_palette = Arc::new(RwLock::new(config.palette.clone()));
    let sixel_enabled = Arc::new(AtomicBool::new(config.sixel));
    let iip_enabled = Arc::new(AtomicBool::new(config.iip));
    let pending_colors: PendingColors = Arc::new(Mutex::new(Vec::new()));
    let listener = Listener {
        wake: wake_signal,
        events: events_sink,
        write_queue: write_queue.clone(),
        stats: stats.clone(),
        sixel: sixel_enabled.clone(),
        pending_colors: pending_colors.clone(),
    };

    // ---- Term + 快照恢复：读线程必须等 restore 完成后才能启动 ----
    let term_config = TermConfig {
        scrolling_history: config.scrollback,
        // alacritty 0.26 的 kitty 键盘栈在“set 不 push 后 query / set-push-pop”
        // 两处不符合 kitty 规范，因此由 core 的 KeyboardScanner 维护状态；
        // 这里关掉 alacritty 的实现，避免重复回包。
        kitty_keyboard: false,
        // OSC 52 由 core 的 OscScanner 统一处理（带 1 MiB 上限并转成 CoreEvent）；
        // 关掉 alacritty 内建实现，避免同一条序列被写两次。
        osc52: Osc52::Disabled,
        ..TermConfig::default()
    };
    let mut term = Term::new(term_config.clone(), &size, listener.clone());
    // session v3：在启动读线程之前恢复屏幕/滚动历史。后端此时可能已经 spawn，
    // 但没有任何字节被 read/feed 进 Term，因此快照看到的一定是空 Term。
    // 恢复只影响文本；失败（尺寸变化/版本不符/损坏）按“历史丢失、pane 正常”
    // 处理，不阻塞启动。
    if let Some(snapshot) = restore {
        match restore_scrollback(&mut term, &snapshot) {
            Ok(report) => eprintln!(
                "[pty] scrollback preload: history={} visible={} dropped={} skipped_cells={} skipped_zerowidth={}",
                report.history_lines,
                report.visible_lines,
                report.dropped_history,
                report.skipped_cells,
                report.skipped_zerowidth
            ),
            Err(error) => eprintln!("[pty] scrollback preload 失败，回退空屏: {error}"),
        }
    }
    let palette = shared_palette.clone();
    let stats_actor = stats.clone();
    let mode_bits = Arc::new(std::sync::atomic::AtomicU32::new(term.mode().bits()));
    let keyboard_flags = Arc::new(AtomicU8::new(0));
    let modify_other_keys = Arc::new(AtomicU8::new(0));
    let c0 = term.grid().cursor.point;
    let cursor_bits = Arc::new(std::sync::atomic::AtomicU64::new(
        ((c0.line.0 as u64) << 32) | (c0.column.0 as u64 & 0xffff),
    ));
    let scroll = Arc::new(std::sync::atomic::AtomicU64::new(pack_scroll(
        term.grid().display_offset(),
        term.grid().history_size(),
    )));
    let read_only = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // 录制 buffer 按需增长（默认关闭）：64 MiB 上限只在真正录制时才会分配。
    let recorder = Arc::new(Recorder::default());
    let grid_lines = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut iip = IipFilter::new();
    iip.set_cell_size(config.cell_width.max(1), config.cell_height.max(1));

    // ---- 读线程：PTY 与插件 transport 共用 pump_reader（只 read + 有界 send）----
    // 两种后端共用同一段“有界背压、绝不丢字节”的逻辑；EOF（`Ok(0)`）统一由
    // `pump_reader` 发 `Ctrl::PtyClosed`，actor 侧的收尾路径也完全一致。
    // PTY 额外把 master dup 一份给读线程，用 tcgetpgrp 观察前台命令退出。
    //
    // 必须在 `restore` 之后再启动：否则 shell prompt 可能在快照恢复前进入 Term。
    // 子进程可以在更早的 backend 建立阶段启动，输出只会停在 PTY/socket 缓冲里。
    let fg_fd = match &control {
        BackendControl::Pty { master } => master.as_raw_fd().and_then(|fd| {
            let dup = unsafe { libc::dup(fd) };
            (dup >= 0).then_some(dup)
        }),
        BackendControl::Plugin(_) => None,
    };
    let ctrl_tx_reader = ctrl_tx.clone();
    let stop_reader = stop.clone();
    let reader_thread = match thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || pump_reader(reader, pty_tx, ctrl_tx_reader, fg_fd, stop_reader))
    {
        Ok(thread) => thread,
        Err(error) => {
            // spawn 失败时闭包/其捕获的 fg_fd 已被丢弃（i32 不是 RAII）；
            // 手动关闭 dup，避免每次启动失败泄漏一个 fd。
            if let Some(fd) = fg_fd {
                unsafe { libc::close(fd) };
            }
            return Err(error);
        }
    };

    // ---- 写线程：PTY master writer 或插件 transport 写半边 ----
    let writer_queue = write_queue.clone();
    let writer_thread = thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            while let Some(bytes) = writer_queue.pop() {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
                let _ = writer.flush();
            }
            // 写端结束：后续 push 直接 Closed（不再堆积/刷日志）。
            writer_queue.close();
        })?;

    // ---- actor 线程 ----
    let actor = Actor {
        term,
        term_config,
        processor: Processor::new(),
        osc: OscScanner::new(),
        keyboard: KeyboardScanner::new(config.keyboard_protocol),
        sixel: SixelFilter::new(),
        sixel_enabled: sixel_enabled.clone(),
        sixel_scrolling: config.sixel_scrolling,
        iip,
        iip_enabled: iip_enabled.clone(),
        output_filter: config.output_filter.clone(),
        cell_width: config.cell_width.max(1),
        cell_height: config.cell_height.max(1),
        images: ImageStore::default(),
        kitty: KittyParser::new(),
        kitty_store: KittyStore::default(),
        query_tail: Vec::new(),
        image_clear: ImageClearScanner::default(),
        image_clear_split: ImageClearBoundaryScanner::default(),
        color_queries: ColorQueryScanner::default(),
        pty_rx,
        ctrl_rx,
        pull_tx,
        pull_rx: pull_rx.clone(),
        palette,
        pending_colors,
        stats: stats_actor,
        control,
        size,
        wake: listener.wake.clone(),
        events: listener.events.clone(),
        write_queue: write_queue.clone(),
        mode_bits: mode_bits.clone(),
        modify_other_keys: modify_other_keys.clone(),
        keyboard_flags: keyboard_flags.clone(),
        shell_pgid,
        current_pgid: shell_pgid,
        keyboard_owner_pgid: 0,
        pointer_owner_pgid: 0,
        cursor_bits: cursor_bits.clone(),
        scroll: scroll.clone(),
        read_only: read_only.clone(),
        recorder: recorder.clone(),
        mouse_presses: [None; 6],
        sel_anchor: None,
        pty_closed: false,
        force_full: false,
        refresh_zerowidth: false,
        search_span: None,
        scroll_on_output: config.scroll_on_output,
        grid_lines: grid_lines.clone(),
    };
    let actor_thread = thread::Builder::new()
        .name("term-actor".into())
        .spawn(move || actor.run())?;

    Ok(PaneHandle {
        write_queue: write_queue.clone(),
        ctrl_tx,
        pull_rx,
        events_rx,
        exit_pending,
        stop,
        transport_shutdown,
        events_wake_rx,
        wake_rx,
        stats,
        mode_bits,
        modify_other_keys,
        keyboard_flags,
        cursor_bits,
        scroll,
        read_only,
        recorder,
        grid_lines: grid_lines.clone(),
        pull_seq: AtomicU64::new(0),
        pull_needs_full: AtomicBool::new(false),
        child,
        threads: vec![reader_thread, writer_thread, actor_thread],
        grid: size,
        exited: false,
    })
}

/// Flatpak 沙箱内是否有 `flatpak-spawn` 可用。
fn flatpak_spawn_available() -> bool {
    let in_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| dir.join("flatpak-spawn").is_file())
    });
    in_path || Path::new("/usr/bin/flatpak-spawn").is_file()
}

/// Flatpak 沙箱内默认用 `flatpak-spawn --host` 启动宿主 shell，避免终端困在
/// runtime 的 `/bin/sh` 里；设置 `XTERVO_FLATPAK_SANDBOX_SHELL=1` 可显式回退
/// 沙箱内 shell。
fn flatpak_host_shell_enabled() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
        && std::env::var_os("XTERVO_FLATPAK_SANDBOX_SHELL").is_none()
        && flatpak_spawn_available()
}

/// 构造 PTY 子进程命令。`host_shell=true` 时经 flatpak-spawn 在宿主运行。
fn build_pty_command(config: &PaneConfig, shell: &str, host_shell: bool) -> CommandBuilder {
    if host_shell {
        let mut cmd = CommandBuilder::new("flatpak-spawn");
        cmd.arg("--host");
        cmd.arg("--watch-bus");
        let cwd = config
            .cwd
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        if let Some(cwd) = cwd {
            cmd.arg(format!("--directory={}", cwd.display()));
        }
        for (k, v) in &config.env {
            cmd.arg(format!("--env={k}={v}"));
        }
        cmd.arg("--env=TERM=xterm-256color");
        cmd.arg("--env=COLORTERM=truecolor");
        cmd.arg("--");
        cmd.arg(shell);
        for arg in &config.args {
            cmd.arg(arg);
        }
        return cmd;
    }
    let mut cmd = CommandBuilder::new(shell);
    for arg in &config.args {
        cmd.arg(arg);
    }
    if let Some(cwd) = &config.cwd {
        cmd.cwd(cwd);
    }
    for (k, v) in &config.env {
        cmd.env(k, v);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd
}

/// 打开 PTY + 启动 shell：返回读端/写端/子进程/master。
///
/// 原 `spawn` 的开头部分原样搬入；PTY 尺寸、环境、`TERM` 与关闭 slave 的
/// 顺序都不变，保证默认路径行为逐字一致。
fn spawn_pty_io(
    config: &PaneConfig,
) -> std::io::Result<(
    Box<dyn Read + Send>,
    Box<dyn Write + Send>,
    Box<dyn portable_pty::Child + Send + Sync>,
    Box<dyn MasterPty + Send>,
)> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: config.rows,
            cols: config.cols,
            pixel_width: config.cols.saturating_mul(config.cell_width.max(1)),
            pixel_height: config.rows.saturating_mul(config.cell_height.max(1)),
        })
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let PtyPair { master, slave } = pair;

    let shell = config
        .shell
        .clone()
        .or_else(|| std::env::var("SHELL").ok())
        .unwrap_or_else(|| "/bin/bash".to_string());
    let cmd = build_pty_command(config, &shell, flatpak_host_shell_enabled());

    let child = slave
        .spawn_command(cmd)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    // slave 必须立刻关闭，否则 PTY 永远不会 EOF。
    drop(slave);

    let reader = master
        .try_clone_reader()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let writer = master
        .take_writer()
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok((reader, writer, child, master))
}

/// 搜索 query → alacritty RegexSearch 模式。
///
/// - 纯文本模式先转义元字符；
/// - `match_case` 用内联组强制（alacritty 默认按“是否含大写”启发式决定，
///   不能表达用户显式开关，所以这里始终写 `(?i:...)` / `(?-i:...)`）。
fn search_pattern(query: &str, options: SearchOptions) -> String {
    let body = if options.regex {
        query.to_string()
    } else {
        regex_escape(query)
    };
    if options.match_case {
        format!("(?-i:{body})")
    } else {
        format!("(?i:{body})")
    }
}

/// 转义正则元字符：搜索框按「纯文本」语义处理。
fn regex_escape(query: &str) -> String {
    const SPECIAL: &str = "\\^$.|?*+()[]{}";
    let mut out = String::with_capacity(query.len() + 8);
    for c in query.chars() {
        if SPECIAL.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// 从命中起点/终点前进或后退一格，用于下一次搜索的 exclusive origin。
///
/// 正向搜索必须越过当前命中（+1 格），反向搜索必须退到命中起点前一格
/// （-1 格）；否则 alacritty 的 `search_next` 会把当前命中再次算进来，
/// Shift+Enter 会“原地不动”。越过最后/第一格时按 grid 环绕到另一端。
fn step_search_point<T: EventListener>(term: &Term<T>, point: Point, forward: bool) -> Point {
    let grid = term.grid();
    let cols = term.columns();
    let last_col = Column(cols.saturating_sub(1));
    if forward {
        if point.column.0 + 1 < cols {
            Point::new(point.line, Column(point.column.0 + 1))
        } else if point.line < grid.bottommost_line() {
            Point::new(point.line + 1, Column(0))
        } else {
            Point::new(grid.topmost_line(), Column(0))
        }
    } else if point.column.0 > 0 {
        Point::new(point.line, Column(point.column.0 - 1))
    } else if point.line > grid.topmost_line() {
        Point::new(point.line - 1, last_col)
    } else {
        Point::new(grid.bottommost_line(), last_col)
    }
}

/// 用 alacritty `RegexIter` 扫描整个 grid（scrollback + 视口），返回
/// `(当前命中 1-based 序号, 匹配总数)`。
///
/// 与 `Term::search_next` 共用同一套 regex/grid 语义，因此换行、宽字符、
/// 大小写内联组的结果与高亮一致；不经过 `Frame`，也不在 UI 线程扫文本。
/// `found` 一定来自同一 `term`+`regex` 的 `search_next`，正常都能在迭代中
/// 找到；万一坐标未命中（例如极端并发滚动），序号回退为 1。
fn count_search_matches<T: EventListener>(
    term: &Term<T>,
    regex: &mut RegexSearch,
    found: &std::ops::RangeInclusive<Point>,
) -> (usize, usize) {
    let grid = term.grid();
    let start = Point::new(grid.topmost_line(), Column(0));
    let end = Point::new(
        grid.bottommost_line(),
        Column(term.columns().saturating_sub(1)),
    );
    let mut total = 0usize;
    let mut index = 0usize;
    for m in RegexIter::new(start, end, Direction::Right, term, regex) {
        total += 1;
        if index == 0 && m.start() == found.start() && m.end() == found.end() {
            index = total;
        }
    }
    if total > 0 && index == 0 {
        index = 1;
    }
    (index, total)
}

fn selection_span<T: EventListener>(
    term: &Term<T>,
    rows: usize,
    cols: usize,
    offset: usize,
) -> Option<Span> {
    let range = term.selection.as_ref()?.to_range(term)?;
    if rows == 0 || cols == 0 {
        return None;
    }
    let off = offset as i32;
    let mut start_line = range.start.line.0 + off;
    let mut end_line = range.end.line.0 + off;
    if end_line < 0 || start_line >= rows as i32 {
        return None;
    }
    let mut start_col = range.start.column.0;
    let mut end_col = range.end.column.0;
    // 选区一端在视口外：被裁掉的是整行/多行，可见端必须从边界列开始/结束，
    // 不能沿用另一端格子的列。否则跨页拖选时顶部/底部可见行会丢字母，
    // 极端情况下 start_col > end_col 会让整行高亮消失（看起来像「选不了」）。
    if start_line < 0 {
        start_line = 0;
        start_col = 0;
    }
    if end_line >= rows as i32 {
        end_line = rows as i32 - 1;
        end_col = cols - 1;
    }
    let clamp_line = |l: i32| l.clamp(0, rows as i32 - 1) as u16;
    Some(Span {
        start_line: clamp_line(start_line),
        start_col: start_col.min(cols - 1) as u16,
        end_line: clamp_line(end_line),
        end_col: end_col.min(cols - 1) as u16,
    })
}

/// 把一块真正交给 vte 的字节喂给 parser，然后刷新 grid 行数诊断快照。
///
/// RowId 改造后 xtervo 不再自行累计 `scroll_total`：图片锚点只认 alacritty
/// `RowId`，滚动/历史淘汰由 `Grid::find_row_id` 直接判定。
fn advance_and_publish_grid_lines<T: EventListener>(
    term: &mut Term<T>,
    processor: &mut Processor,
    grid_lines_slot: Option<&std::sync::atomic::AtomicU64>,
    chunk: &[u8],
) {
    processor.advance(term, chunk);
    let snap = ((term.grid().history_size() as u64) << 32)
        | (term.grid().total_lines() as u64 & 0xffff_ffff);
    if let Some(slot) = grid_lines_slot {
        slot.store(snap, std::sync::atomic::Ordering::Relaxed);
    }
}

/// actor 侧的后端控制面：PTY 用 `MasterPty::resize`，插件用 `TransportControl`。
///
/// PTY 的 `close` 是空操作：actor drop 时 master 自然关闭，与接线前一致。
enum BackendControl {
    Pty { master: Box<dyn MasterPty + Send> },
    Plugin(Box<dyn crate::transport::TransportControl + Send>),
}

impl BackendControl {
    /// 网格尺寸变化：PTY 额外带像素尺寸（按当前 cell 尺寸换算），失败忽略。
    fn resize(&mut self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        match self {
            Self::Pty { master } => {
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: cols.saturating_mul(cell_width.max(1)),
                    pixel_height: rows.saturating_mul(cell_height.max(1)),
                });
            }
            Self::Plugin(control) => control.resize(cols, rows),
        }
    }

    fn close(&mut self) {
        if let Self::Plugin(control) = self {
            control.close();
        }
    }
}

struct Actor {
    term: Term<Listener>,
    /// 当前生效的 alacritty 配置（动态 scrollback 预算用）。
    term_config: TermConfig,
    processor: Processor,
    /// 通知/进度/OSC 7 扫描：alacritty 不暴露 OSC 9/777，需旁路扫原始字节。
    osc: OscScanner,
    /// kitty flags 栈 + xterm modifyOtherKeys 扫描（alacritty 栈语义不完整）。
    keyboard: KeyboardScanner,
    /// Sixel DCS 过滤器：把图片字节从 vte 输入里摘掉。
    sixel: SixelFilter,
    /// 与 Listener 共享的开关（DA1 判定 + 是否解码/渲染图片）。
    sixel_enabled: Arc<AtomicBool>,
    /// 图片是否跟随滚动历史。
    sixel_scrolling: bool,
    /// iTerm2 IIP 流式过滤器（OSC 1337 File）。
    iip: IipFilter,
    /// IIP 开关：关闭时只吞序列，不解码/渲染。
    iip_enabled: Arc<AtomicBool>,
    /// 插件输出过滤器；None 时 feed 完全走原路径。
    output_filter: Option<OutputFilterHandle>,
    /// 终端 cell 像素宽/高（图片 cell 覆盖范围与文本擦除判定）。
    cell_width: u16,
    cell_height: u16,
    /// 已解码的 Sixel/IIP 图片（按创建顺序，超出预算淘汰最旧）。
    images: ImageStore,
    /// Kitty graphics APC 过滤器/解析器。
    kitty: KittyParser,
    /// Kitty 图片资源 + placement（协议 id 与稳定 RowId 分离）。
    kitty_store: KittyStore,
    /// XTWINOPS (CSI 16t/14t) 跨 chunk 扫描尾部。
    query_tail: Vec<u8>,
    /// 清屏/备用屏切换检测：这些序列让 alacritty 清屏，图片也必须一起清。
    image_clear: ImageClearScanner,
    /// 同一 chunk 内 clear 与 Kitty APC 的字节序切分点。
    image_clear_split: ImageClearBoundaryScanner,
    /// OSC 调色板 query 的字节序切分点（query 必须返回当时的颜色）。
    color_queries: ColorQueryScanner,
    pty_rx: Receiver<(Vec<u8>, i32)>,
    ctrl_rx: Receiver<Ctrl>,
    pull_tx: Sender<(u64, Box<Frame>)>,
    /// 拉帧响应通道的接收端克隆：仅在容量 1 被迟到响应占住时由 actor 自行排空，
    /// 保证 actor 永远不因 UI 超时而阻塞。
    pull_rx: Receiver<(u64, Box<Frame>)>,
    palette: Arc<RwLock<Palette>>,
    /// 与 Listener 共享的 OSC 颜色查询队列，在每批 vte 字节后回包。
    pending_colors: PendingColors,
    stats: Arc<PaneStats>,
    /// 后端控制面：PTY 走 `MasterPty::resize`，插件走 `TransportControl`。
    control: BackendControl,
    size: GridSize,
    wake: WakeSignal,
    events: EventSink,
    /// 与 Listener 共享的 PTY 写 backlog（actor 只 push，永不阻塞）。
    write_queue: Arc<WriteQueue>,
    /// 模式位快照，供 UI 无阻塞查询（见 [`PaneHandle::mode`]）。
    mode_bits: Arc<std::sync::atomic::AtomicU32>,
    /// modifyOtherKeys 等级快照（0 关闭；见 [`PaneHandle::modify_other_keys`]）。
    modify_other_keys: Arc<AtomicU8>,
    /// kitty flags 快照（含 main/alternate screen 栈；见 [`PaneHandle::keyboard_flags`]）。
    keyboard_flags: Arc<AtomicU8>,
    /// 直接子进程（shell）的进程组 id：`tcgetpgrp` 回到它表示前台命令已退出。
    shell_pgid: i32,
    /// 当前 feed 的 PTY chunk 读取时的前台 pgrp（0 = 插件 transport）。
    current_pgid: i32,
    /// 最近一次声明 kitty/modifyOtherKeys 的 pgrp；只有 owner 退出/回到
    /// shell 才复位，codex→git→codex 返回父 TUI 时不会被误清。
    keyboard_owner_pgid: i32,
    /// 最近一次启用鼠标/焦点上报（1000/1002/1003/1004/1005/1006）的 pgrp；
    /// 应用崩溃或被 kill 时常忘记关闭这些模式，前台回到 shell/owner 消失时
    /// 必须复位，否则鼠标移动会被回显成 `^[[<35;48;10M` 之类可见乱码。
    pointer_owner_pgid: i32,
    /// 光标快照，供 IME/焦点同步（不依赖 UI 拉帧）。
    cursor_bits: Arc<std::sync::atomic::AtomicU64>,
    /// 滚动位置快照（打包 offset/history），供 UI 无阻塞查询。
    scroll: Arc<std::sync::atomic::AtomicU64>,
    /// Read Only 原子标志：actor 写 PTY 前再检查一次，丢弃已入队的输入。
    read_only: Arc<std::sync::atomic::AtomicBool>,
    /// 每个按键最近一次 press 是否成功进入写队列（`None` = 没有待配对 press）。
    /// release 只在对应 press 已入队时才写入，避免队列满时产生孤立 release。
    mouse_presses: [Option<bool>; 6],
    /// 会话录制器：在输出过滤器/解析之前抓 PTY 原始字节。
    recorder: RecorderHandle,
    /// 选区锚点（网格坐标）；反向选择时用来保持两端 side 一致。
    sel_anchor: Option<Point>,
    pty_closed: bool,
    force_full: bool,
    /// 零宽字符到达后要求下一次整帧重取时扫描组合字符（见 feed）。
    refresh_zerowidth: bool,
    search_span: Option<Span>,
    /// 收到输出后是否强制回到底部（GNOME scroll-on-output）。
    scroll_on_output: bool,
    /// 网格行数快照（high 32 = history_size，low 32 = total_lines）。
    /// 诊断用：scrollback 内存 ≈ total_lines × columns × size_of::<Cell>()。
    grid_lines: Arc<std::sync::atomic::AtomicU64>,
}

/// 单图 + 全部图片的像素预算：UI 侧缓存 Slint Image 还会再占一份，所以这里
/// 限制得比“单图 16 MP（64 MiB）”宽不了多少。
/// alacritty 单元格字节数：`total_lines × columns × CELL_BYTES` 可作为
/// scrollback 存储（含 alacritty 的 1000 行 cache）的内存估计。
pub const CELL_BYTES: usize = std::mem::size_of::<alacritty_terminal::term::cell::Cell>();

const MAX_STORED_IMAGES: usize = 64;
const MAX_STORED_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// 检测 `CSI Ps X`（ECH，擦除字符）并返回参数。dsh-tui 用 ECH 释放旧图；
/// 图片像素不在 cell 中，必须显式擦除对应矩形。
fn erase_char_params(bytes: &[u8], after: usize, out: &mut Vec<Option<u16>>) -> bool {
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j < bytes.len() && matches!(bytes[j], 0x30..=0x3f) {
                j += 1;
            }
            // 只认结束于本 chunk 新字节的 ECH；tail 里已经扫描过的序列
            // 不能下一块再清一次图片。
            if j < bytes.len() && bytes[j] == b'X' && j + 1 > after {
                let params = std::str::from_utf8(&bytes[i + 2..j]).unwrap_or("");
                // ECH 可以有多个参数，按每个参数各擦一次当前光标位置。
                for value in params.split(';').map(str::trim).filter(|v| !v.is_empty()) {
                    out.push(value.parse::<u16>().ok());
                }
                if params.is_empty() {
                    out.push(None);
                }
            }
        }
        i += 1;
    }
    !out.is_empty()
}

/// ECH 擦除的 cell 区间（左闭右开）。
///
/// alacritty 的 ECH 从光标列开始向右擦除 `Ps` 格、光标不移动；参数缺省为 1，
/// 超出屏宽时夹到列数。图片擦除必须用同一几何，否则贴左边缘的图会漏擦。
fn ech_erase_range(cursor_col: usize, cells: Option<u16>, cols: usize) -> (usize, usize) {
    let width = cells.unwrap_or(1).max(1) as usize;
    let start = cursor_col.min(cols);
    (start, start.saturating_add(width).min(cols))
}

/// 会清空整屏/切换备用屏、因而必须清除内联图片的转义序列。
///
/// 粗粒度清屏（Escape 2J/3J、进入/离开备用屏、RIS）会清全部图片。
const IMAGE_CLEAR_SEQUENCES: [&[u8]; 8] = [
    b"\x1b[2J",
    b"\x1b[3J",
    b"\x1b[?1049h",
    b"\x1b[?1049l",
    b"\x1b[?1047h",
    b"\x1b[?1047l",
    b"\x1b[?47h",
    b"\x1b[?47l",
];

/// 跨 chunk 检测清屏序列；最多保留 8 字节尾巴，不复制整块 PTY 数据。
#[derive(Default)]
struct ImageClearScanner {
    tail: Vec<u8>,
    /// 本 chunk/尾部拼接里的 ECH 宽度；由 actor 取 vte 处理后光标左侧的矩形。
    ech: Vec<Option<u16>>,
}

impl ImageClearScanner {
    fn feed(&mut self, bytes: &[u8]) -> bool {
        // 把上一块尾部拼进来，统一做 chunk 内扫描；旧实现逐 pattern 处理跨边界，
        // 这里同时覆盖 ECH 这类参数长度不固定的序列。
        let old_len = self.tail.len();
        let mut buf = Vec::with_capacity(old_len + bytes.len());
        buf.extend_from_slice(&self.tail);
        buf.extend_from_slice(bytes);
        // 只匹配“结束于新字节”的序列；tail 中已完整处理的 2J 不能在下一块
        // 再命中，否则会误清掉紧接着 place 的图片。
        let hit = IMAGE_CLEAR_SEQUENCES.iter().any(|pattern| {
            buf.windows(pattern.len())
                .enumerate()
                .any(|(i, w)| i + pattern.len() > old_len && w == *pattern)
        });
        self.ech.clear();
        erase_char_params(&buf, old_len, &mut self.ech);
        // 保留末尾 32 字节：ECH 参数/跨 chunk 边界都足够。
        let keep = 32.min(buf.len());
        self.tail.clear();
        if keep > 0 {
            self.tail.extend_from_slice(&buf[buf.len() - keep..]);
        }
        hit
    }
}

/// 在原始 PTY 字节流里找整屏清除序列的**结束位置**（相对本 chunk）。
///
/// `KittyParser::feed` 会一次性解析整块输入并更新自己的 image index；如果
/// 同一 chunk 里 clear 之后还有 transmit，等 actor 处理到 clear 再
/// `kitty.reset()` 就会把 parser 已登记的新图一起抹掉，而 `KittyStore`
/// 仍保留它，后续 place 得到 ENOENT。这里先按 clear 边界把 chunk 切开，
/// 逐段喂 parser，保证 clear 在 parser 看到之后字节之前生效。
///
/// 只用于切分位置：是否真的清图仍由 [`ImageClearScanner`] 在 vte 真正
/// 收到的字节上判定。原始扫描可能把 APC payload 中的畸形 `ESC[2J` 也当成
/// 边界，多切一刀不影响 parser 的流式状态。
#[derive(Default)]
struct ImageClearBoundaryScanner {
    tail: Vec<u8>,
}

impl ImageClearBoundaryScanner {
    fn feed(&mut self, bytes: &[u8]) -> Vec<usize> {
        // 所有 pattern 都以 ESC 开头；tail 为空且本块没有 ESC 时不可能命中，
        // 也不需要保留 tail（未来 pattern 只能从未来字节里的 ESC 开始）。
        if self.tail.is_empty() && !bytes.contains(&0x1b) {
            return Vec::new();
        }
        let old_len = self.tail.len();
        let mut buf = Vec::with_capacity(old_len + bytes.len());
        buf.extend_from_slice(&self.tail);
        buf.extend_from_slice(bytes);
        let mut ends = Vec::new();
        for pattern in IMAGE_CLEAR_SEQUENCES {
            for (i, window) in buf.windows(pattern.len()).enumerate() {
                if window == pattern {
                    let end = i + pattern.len();
                    // 只切“结束于本块新字节”的位置；tail 里已处理的序列
                    // 不能在下一块重复切分。
                    if end > old_len {
                        ends.push(end - old_len);
                    }
                }
            }
        }
        ends.sort_unstable();
        ends.dedup();
        let keep = 32.min(buf.len());
        self.tail.clear();
        if keep > 0 {
            self.tail.extend_from_slice(&buf[buf.len() - keep..]);
        }
        ends
    }
}

/// OSC 4/10/11/12 调色板序列的流式扫描状态。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ColorQueryScan {
    #[default]
    Ground,
    Escape,
    /// `ESC ]` 之后、命令码结束（`;`）之前。
    Code,
    /// `Code` 里遇到 ESC，等下一个字节判断是否 ST。
    CodeEscape,
    /// 已确认是 OSC 4/10/11/12，等待 BEL/ST 结束。
    Palette,
    PaletteEscape,
    /// 其他 OSC，等待 BEL/ST 结束。
    Other,
    OtherEscape,
}

/// 找到 OSC 4/10/11/12 序列的结束位置（相对本 chunk）。
///
/// 调色板查询必须在**当时**的 Term 颜色上回包：`Listener` 回调时借不到
/// Term，只能先入队；若整个 chunk 解析完才 flush，同 chunk 后到的 set 会
/// 改写前一个 query 的答案。这里按序列结束位置切段，段后立即 flush，
/// 与拆成多个 chunk 的语义一致。
#[derive(Default)]
struct ColorQueryScanner {
    state: ColorQueryScan,
    code: Vec<u8>,
    /// 命令码超过识别长度或含非法字节：本序列按非调色板 OSC 处理。
    code_unknown: bool,
}

impl ColorQueryScanner {
    fn feed(&mut self, bytes: &[u8]) -> Vec<usize> {
        if self.state == ColorQueryScan::Ground && !bytes.contains(&0x1b) {
            return Vec::new();
        }
        let mut ends = Vec::new();
        for (i, &b) in bytes.iter().enumerate() {
            self.state = match self.state {
                ColorQueryScan::Ground => {
                    if b == 0x1b {
                        ColorQueryScan::Escape
                    } else {
                        ColorQueryScan::Ground
                    }
                }
                ColorQueryScan::Escape => {
                    if b == b']' {
                        self.code.clear();
                        self.code_unknown = false;
                        ColorQueryScan::Code
                    } else if b == 0x1b {
                        // ESC ESC：第二个仍可能是 OSC 前缀。
                        ColorQueryScan::Escape
                    } else {
                        ColorQueryScan::Ground
                    }
                }
                ColorQueryScan::Code => {
                    if b == b';' {
                        let palette = !self.code_unknown
                            && matches!(self.code.as_slice(), b"4" | b"10" | b"11" | b"12");
                        if palette {
                            ColorQueryScan::Palette
                        } else {
                            ColorQueryScan::Other
                        }
                    } else if b == 0x07 {
                        ColorQueryScan::Ground
                    } else if b == 0x1b {
                        ColorQueryScan::CodeEscape
                    } else if b == 0x18 || b == 0x1a {
                        ColorQueryScan::Ground
                    } else if self.code.len() < 8 {
                        self.code.push(b);
                        ColorQueryScan::Code
                    } else {
                        self.code_unknown = true;
                        ColorQueryScan::Code
                    }
                }
                ColorQueryScan::CodeEscape => {
                    if b == b'\\' || b == 0x9c {
                        ColorQueryScan::Ground
                    } else if b == 0x1b {
                        ColorQueryScan::CodeEscape
                    } else {
                        // 命令码里出现 ESC 内容：不是合法的调色板查询。
                        ColorQueryScan::Other
                    }
                }
                ColorQueryScan::Palette => match b {
                    0x07 => {
                        ends.push(i + 1);
                        ColorQueryScan::Ground
                    }
                    0x1b => ColorQueryScan::PaletteEscape,
                    0x9c => {
                        ends.push(i + 1);
                        ColorQueryScan::Ground
                    }
                    0x18 | 0x1a => ColorQueryScan::Ground,
                    _ => ColorQueryScan::Palette,
                },
                ColorQueryScan::PaletteEscape => {
                    if b == b'\\' {
                        ends.push(i + 1);
                        ColorQueryScan::Ground
                    } else if b == 0x9c {
                        ends.push(i + 1);
                        ColorQueryScan::Ground
                    } else if b == 0x1b {
                        // ESC ESC \：后一组才是 ST。
                        ColorQueryScan::PaletteEscape
                    } else if b == 0x18 || b == 0x1a {
                        ColorQueryScan::Ground
                    } else {
                        ColorQueryScan::Palette
                    }
                }
                ColorQueryScan::Other => match b {
                    0x07 | 0x9c | 0x18 | 0x1a => ColorQueryScan::Ground,
                    0x1b => ColorQueryScan::OtherEscape,
                    _ => ColorQueryScan::Other,
                },
                ColorQueryScan::OtherEscape => {
                    if b == b'\\' || b == 0x9c {
                        ColorQueryScan::Ground
                    } else if b == 0x1b {
                        ColorQueryScan::OtherEscape
                    } else if b == 0x18 || b == 0x1a {
                        ColorQueryScan::Ground
                    } else {
                        ColorQueryScan::Other
                    }
                }
            };
        }
        ends
    }
}

/// 图片来自哪种协议；两种图片共用一个 ID 空间与预算，但可以各自开关/清除。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageKind {
    Sixel,
    Iip,
}

/// actor 内保存的一张已解码内联图片（Sixel 或 IIP）。
struct StoredImage {
    /// 与 terminal placement 同生命周期；仅用于可访问/擦除判断。
    id: u64,
    /// 源像素生命周期标识。UI 以它缓存纹理和灯箱 source。
    source_id: u64,
    kind: ImageKind,
    /// 创建时光标所在 grid 行的稳定身份（`Grid::row_id`）。
    ///
    /// placement 的位置只认它：`find_row_id` 找不到说明该逻辑行已被
    /// reset/清屏/历史淘汰/切到备用屏，必须显式删除，绝不回退到
    /// `scroll_total` 或绝对行号推算。
    row_id: u64,
    /// `sixel_scrolling=false` 时使用：创建（或切到固定模式）时的视口行，
    /// 滚动时固定在屏幕上；`row_id` 仍负责判定逻辑行是否还存在。
    fixed_row: Option<i32>,
    col: u16,
    width: u32,
    height: u32,
    data: Arc<[u8]>,
    bytes: usize,
}

#[derive(Default)]
struct ImageStore {
    images: VecDeque<StoredImage>,
    bytes: usize,
    next_id: u64,
    next_source_id: u64,
}

impl ImageStore {
    fn clear(&mut self) {
        self.images.clear();
        self.bytes = 0;
    }

    /// 只清除某一种协议的图片（关闭 Sixel 时不影响 IIP，反之亦然）。
    fn clear_kind(&mut self, kind: ImageKind) {
        let mut removed = 0usize;
        self.images.retain(|image| {
            if image.kind == kind {
                removed += image.bytes;
                false
            } else {
                true
            }
        });
        self.bytes = self.bytes.saturating_sub(removed);
    }

    /// 锚定到光标处的 Sixel 图片。`row_id` 由调用方从当前光标 grid 行读取
    /// （`Grid::row_id(cursor.line)`）。
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        kind: ImageKind,
        image: SixelImage,
        cursor: Point,
        row_id: u64,
        display_offset: usize,
        scrolling: bool,
        cols: usize,
    ) {
        self.push_rgba(
            kind,
            image.width,
            image.height,
            image.rgba,
            cursor,
            row_id,
            display_offset,
            scrolling,
            cols,
        );
    }

    /// 锚定到光标处的一张 RGBA 图片。`cursor.line` 是 alacritty grid 坐标
    /// （视口底行为 `screen_lines-1`，历史为负）。
    #[allow(clippy::too_many_arguments)]
    fn push_rgba(
        &mut self,
        kind: ImageKind,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        cursor: Point,
        row_id: u64,
        display_offset: usize,
        scrolling: bool,
        cols: usize,
    ) {
        let expected = width as usize * height as usize * 4;
        if width == 0 || height == 0 || rgba.len() != expected || expected > MAX_STORED_IMAGE_BYTES
        {
            return;
        }
        let bytes = rgba.len();
        // 按创建顺序淘汰最旧图片，给新图腾预算。
        while !self.images.is_empty()
            && (self.images.len() >= MAX_STORED_IMAGES
                || self.bytes.saturating_add(bytes) > MAX_STORED_IMAGE_BYTES)
        {
            if let Some(old) = self.images.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            }
        }
        if self.bytes.saturating_add(bytes) > MAX_STORED_IMAGE_BYTES {
            return;
        }
        let col = if cols == 0 {
            0
        } else {
            (cursor.column.0).min(cols - 1) as u16
        };
        let fixed_row = if scrolling {
            None
        } else {
            Some(cursor.line.0.saturating_add(display_offset as i32))
        };
        self.next_id = self.next_id.wrapping_add(1);
        self.next_source_id = self.next_source_id.wrapping_add(1);
        self.bytes += bytes;
        self.images.push_back(StoredImage {
            id: self.next_id,
            source_id: self.next_source_id,
            kind,
            row_id,
            fixed_row,
            col,
            width,
            height,
            data: Arc::from(rgba.into_boxed_slice()),
            bytes,
        });
    }

    /// 运行时切换“图片跟随滚动”。
    ///
    /// 滚动模式只由 `row_id` 解析；切到固定模式时记录**当前**视口行，让
    /// 图片停在切换那一刻的屏幕位置。切回滚动模式直接丢掉 fixed_row，
    /// 逻辑行身份本来就在，不需要重新换算绝对行号。
    fn set_scrolling(&mut self, scrolling: bool, grid: &Grid<Cell>, display_offset: usize) {
        for image in &mut self.images {
            if scrolling {
                image.fixed_row = None;
            } else if image.fixed_row.is_none() {
                if let Some(line) = grid.find_row_id(image.row_id) {
                    image.fixed_row = Some(line.0.saturating_add(display_offset as i32));
                }
            }
        }
    }

    /// 擦除与视口 cell 矩形相交的图片。图片跨多行时整张 drop，等 TUI 重画；
    /// 同行的另一张图片不受影响。
    ///
    /// 图片当前视口行由 `row_id` + `Grid::find_row_id` 解析；固定模式用
    /// `fixed_row`。`row_id` 已找不到的图片交给 [`ImageStore::place`] 显式
    /// drop，这里不做猜测性擦除。
    #[allow(clippy::too_many_arguments)]
    fn erase_viewport_rectangle(
        &mut self,
        grid: &Grid<Cell>,
        row: i64,
        left: usize,
        right: usize,
        display_offset: usize,
        cols: usize,
        rows: usize,
        cell_width: u16,
        cell_height: u16,
    ) {
        if self.images.is_empty() || rows == 0 {
            return;
        }
        let off = display_offset as i64;
        let cell_w = cell_width.max(1) as i64;
        let cell_h = cell_height.max(1) as i64;
        let left = left.min(cols) as i64;
        let right = right.min(cols) as i64;
        if left >= right {
            return;
        }
        let mut removed = 0usize;
        self.images.retain(|image| {
            let top = match image.fixed_row {
                Some(r) => r as i64,
                None => match grid.find_row_id(image.row_id) {
                    Some(line) => line.0 as i64 + off,
                    // 行已消失：交给 place 统一显式删除。
                    None => return true,
                },
            };
            let cell_rows = (image.height as i64 + cell_h - 1) / cell_h;
            let cell_cols = (image.width as i64 + cell_w - 1) / cell_w;
            let image_left = image.col as i64;
            let image_right = image_left + cell_cols.max(1);
            let intersects = row >= top
                && row < top + cell_rows.max(1)
                && left < image_right
                && right > image_left;
            if intersects {
                removed += image.bytes;
                false
            } else {
                true
            }
        });
        self.bytes = self.bytes.saturating_sub(removed);
    }

    /// 将图片锚点展开为当前视口内的 layer placement。
    ///
    /// `row_id` 是唯一位置来源：`find_row_id` 找不到 = 逻辑行已 reset /
    /// 清屏 / 历史淘汰 / 属于非活动屏幕，必须从 store 显式删除，绝不回退
    /// 到 `scroll_total` 或绝对行号。完全在视口外但行仍存在的图片保留，
    /// 以便滚回时重新显示。
    fn place(
        &mut self,
        grid: &Grid<Cell>,
        display_offset: usize,
        rows: usize,
        cols: usize,
        cell_height: u16,
        out: &mut Vec<InlineImage>,
    ) {
        if rows == 0 || cols == 0 {
            return;
        }
        let off = display_offset as i64;
        let screen_rows = rows as i64;
        let cell_h = cell_height.max(1) as i64;
        let mut removed = 0usize;
        self.images.retain(|image| {
            let Some(line) = grid.find_row_id(image.row_id) else {
                removed += image.bytes;
                return false;
            };
            let row = match image.fixed_row {
                Some(row) => row as i64,
                None => line.0 as i64 + off,
            };
            if row >= screen_rows {
                return true;
            }
            let cell_rows = (image.height as i64 + cell_h - 1) / cell_h;
            if row + cell_rows.max(1) <= 0 {
                return true;
            }
            if image.col as usize >= cols {
                return true;
            }
            out.push(InlineImage {
                id: image.id,
                source_id: image.source_id,
                row_id: image.row_id,
                row: row.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                col: image.col,
                width: image.width,
                height: image.height,
                data: image.data.clone(),
                z_index: -1,
                above_text: false,
            });
            true
        });
        self.bytes = self.bytes.saturating_sub(removed);
    }
}

/// Kitty source ID 下界：source_id 在 UI 中是 u64，与 Sixel/IIP 隔离即可。
const KITTY_SOURCE_ID_BASE: u64 = 1 << 62;
/// Kitty placement ID 下界。`InlineImage.id` 在 Slint presenter 里会转成
/// i32 传点击命中，因此必须保持正 i32 范围，不能像 source_id 那样用高位段。
const MAX_KITTY_PLACEMENTS: usize = 4096;

const KITTY_PLACEMENT_ID_BASE: u64 = 1 << 30;
const MAX_KITTY_IMAGES: usize = 256;
const MAX_KITTY_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// 一张 Kitty 图片的不可变像素资源。
struct KittyResource {
    source_id: u64,
    width: u32,
    height: u32,
    data: Arc<[u8]>,
    bytes: usize,
}

/// 一次 Kitty placement。`row_id` 是唯一位置来源；`fixed_row` 预留给
/// 固定滚动策略（当前 Kitty 一律跟随 RowId）。
struct KittyPlacement {
    /// 本地 placement ID，与 Sixel/IIP 共用 Frame 命名空间但使用高位段。
    id: u64,
    /// 协议 `p`（0 = 无显式 placement id）。
    client_id: u32,
    image_id: u32,
    source_id: u64,
    row_id: u64,
    fixed_row: Option<i32>,
    col: u16,
    source_rect: Option<SourceRect>,
    /// 协议 `c/r`；0 表示按源像素与 cell 尺寸推导。
    columns: u16,
    rows: u16,
    cells_w: u16,
    cells_h: u16,
    z_index: i32,
    above_text: bool,
}

#[derive(Default)]
struct KittyStore {
    resources: HashMap<u32, KittyResource>,
    placements: Vec<KittyPlacement>,
    bytes: usize,
    next_placement_id: u64,
    next_source_id: u64,
}

impl KittyStore {
    fn clear(&mut self) {
        self.resources.clear();
        self.placements.clear();
        self.bytes = 0;
    }

    fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.placements.is_empty()
    }

    fn resource_by_source(&self, source_id: u64) -> Option<(u32, u32, Arc<[u8]>)> {
        self.resources
            .values()
            .find(|resource| resource.source_id == source_id)
            .map(|resource| (resource.width, resource.height, resource.data.clone()))
    }

    /// 存入一张已解码的 Kitty 图片，返回被预算淘汰的协议 image id 与是否成功。
    ///
    /// 同一协议 image id 再次传输按 Kitty 规范替换旧资源和全部旧 placement。
    fn insert(&mut self, transmit: TransmitCommand) -> (Vec<u32>, bool) {
        let image = transmit.image;
        let image_id = image.id;
        let bytes = image.rgba.len();
        if bytes == 0 || bytes > MAX_KITTY_IMAGE_BYTES {
            return (Vec::new(), false);
        }

        // 规范要求重传同一 id 时先删除旧图及其 placement。
        self.remove_image(image_id);
        let evicted = self.make_room(bytes);
        if self.bytes.saturating_add(bytes) > MAX_KITTY_IMAGE_BYTES
            || self.resources.len() >= MAX_KITTY_IMAGES
        {
            return (evicted, false);
        }

        self.next_source_id = if self.next_source_id < KITTY_SOURCE_ID_BASE {
            KITTY_SOURCE_ID_BASE + 1
        } else {
            self.next_source_id
                .wrapping_add(1)
                .max(KITTY_SOURCE_ID_BASE + 1)
        };
        let source_id = self.next_source_id;
        self.resources.insert(
            image_id,
            KittyResource {
                source_id,
                width: image.width,
                height: image.height,
                data: Arc::from(image.rgba.into_boxed_slice()),
                bytes,
            },
        );
        self.bytes = self.bytes.saturating_add(bytes);
        (evicted, true)
    }

    /// 在预算内腾出 `needed` 字节；优先淘汰没有 placement 的资源，其次最旧资源。
    fn make_room(&mut self, needed: usize) -> Vec<u32> {
        let mut evicted = Vec::new();
        while self.bytes.saturating_add(needed) > MAX_KITTY_IMAGE_BYTES
            || self.resources.len() >= MAX_KITTY_IMAGES
        {
            let referenced = |id: &u32, placements: &[KittyPlacement]| {
                placements.iter().any(|placement| placement.image_id == *id)
            };
            let victim = self
                .resources
                .keys()
                .copied()
                .find(|id| !referenced(id, &self.placements))
                .or_else(|| {
                    self.resources
                        .iter()
                        .min_by_key(|(_, resource)| resource.source_id)
                        .map(|(id, _)| *id)
                });
            let Some(victim) = victim else {
                break;
            };
            if self.remove_image(victim).is_none() {
                break;
            }
            evicted.push(victim);
        }
        evicted
    }

    fn remove_image(&mut self, image_id: u32) -> Option<KittyResource> {
        let resource = self.resources.remove(&image_id);
        if let Some(resource) = &resource {
            self.bytes = self.bytes.saturating_sub(resource.bytes);
        }
        self.placements
            .retain(|placement| placement.image_id != image_id);
        resource
    }

    fn remove_unreferenced(&mut self) -> Vec<u32> {
        let ids: Vec<u32> = self
            .resources
            .keys()
            .copied()
            .filter(|id| {
                !self
                    .placements
                    .iter()
                    .any(|placement| placement.image_id == *id)
            })
            .collect();
        let mut removed = Vec::new();
        for id in ids {
            if self.remove_image(id).is_some() {
                removed.push(id);
            }
        }
        removed
    }

    /// 放置一张已传输的图片；返回实际目标 cell 宽高（供 C=0 光标移动）。
    fn place(
        &mut self,
        place: PlacementCommand,
        cursor: Point,
        row_id: u64,
        cols: usize,
        cell_width: u16,
        cell_height: u16,
    ) -> Option<(u16, u16)> {
        let resource = self.resources.get(&place.image_id)?;
        let (source_w, source_h) = place
            .source_rect
            .map_or((resource.width, resource.height), |rect| (rect.w, rect.h));
        let (cells_w, cells_h) = kitty_cells(
            place.columns,
            place.rows,
            source_w,
            source_h,
            cell_width,
            cell_height,
        );

        if place.placement_id != 0 {
            self.placements.retain(|placement| {
                !(placement.image_id == place.image_id && placement.client_id == place.placement_id)
            });
        }

        self.next_placement_id = if self.next_placement_id < KITTY_PLACEMENT_ID_BASE {
            KITTY_PLACEMENT_ID_BASE + 1
        } else {
            self.next_placement_id
                .wrapping_add(1)
                .max(KITTY_PLACEMENT_ID_BASE + 1)
        };
        let col = if cols == 0 {
            0
        } else {
            (cursor.column.0).min(cols - 1) as u16
        };
        let fixed_row = None;
        // p=0 的重复 place（同图/同位置/同 z）只保留一份；否则每帧重放协议
        // 都会让 placements 无界增长。p!=0 的替换已在上面按 client id 处理。
        if place.placement_id == 0 {
            self.placements.retain(|existing| {
                !(existing.client_id == 0
                    && existing.image_id == place.image_id
                    && existing.row_id == row_id
                    && existing.col == col
                    && existing.source_rect == place.source_rect
                    && existing.z_index == place.z_index)
            });
        }
        if self.placements.len() >= MAX_KITTY_PLACEMENTS {
            // 最老的 placement 先淘汰；像素预算由 resources 单独限制。
            self.placements.remove(0);
        }
        self.placements.push(KittyPlacement {
            id: self.next_placement_id,
            client_id: place.placement_id,
            image_id: place.image_id,
            source_id: resource.source_id,
            row_id,
            fixed_row,
            col,
            source_rect: place.source_rect,
            columns: place.columns,
            rows: place.rows,
            cells_w,
            cells_h,
            z_index: place.z_index,
            above_text: matches!(place.composite, CompositePolicy::AboveText),
        });
        Some((cells_w, cells_h))
    }

    /// cell 尺寸变化后按协议 c/r 重新推导目标 cell 矩形。
    fn retune_cells(&mut self, cell_width: u16, cell_height: u16) {
        let resources = &self.resources;
        for placement in &mut self.placements {
            let Some(resource) = resources.get(&placement.image_id) else {
                continue;
            };
            let (source_w, source_h) = placement
                .source_rect
                .map_or((resource.width, resource.height), |rect| (rect.w, rect.h));
            let (cells_w, cells_h) = kitty_cells(
                placement.columns,
                placement.rows,
                source_w,
                source_h,
                cell_width,
                cell_height,
            );
            placement.cells_w = cells_w;
            placement.cells_h = cells_h;
        }
    }

    /// 把当前视口内的 Kitty placement 展开成 Frame 图片和元数据。
    #[allow(clippy::too_many_arguments)]
    fn place_frame(
        &mut self,
        grid: &Grid<Cell>,
        display_offset: usize,
        rows: usize,
        cols: usize,
        images: &mut Vec<InlineImage>,
        metas: &mut Vec<ImagePlacementMeta>,
    ) {
        if self.placements.is_empty() || rows == 0 || cols == 0 {
            return;
        }
        let off = display_offset as i64;
        let screen_rows = rows as i64;
        let old = std::mem::take(&mut self.placements);
        let mut kept = Vec::with_capacity(old.len());
        let mut visible = Vec::new();

        for placement in old {
            let Some(resource) = self.resources.get(&placement.image_id) else {
                continue;
            };
            let Some(line) = grid.find_row_id(placement.row_id) else {
                // RowId 消失 = 逻辑行被 reset/淘汰，显式丢弃 placement。
                continue;
            };
            let row = match placement.fixed_row {
                Some(row) => row as i64,
                None => line.0 as i64 + off,
            };
            if row >= screen_rows
                || row + placement.cells_h.max(1) as i64 <= 0
                || placement.col as usize >= cols
            {
                kept.push(placement);
                continue;
            }
            visible.push((
                placement,
                resource.data.clone(),
                resource.width,
                resource.height,
            ));
        }

        visible.sort_by(|a, b| {
            a.0.z_index
                .cmp(&b.0.z_index)
                .then_with(|| a.0.id.cmp(&b.0.id))
        });

        for (placement, data, width, height) in visible {
            let meta = ImagePlacementMeta {
                placement_id: placement.id,
                image_id: u64::from(placement.image_id),
                row_id: placement.row_id,
                source_rect: placement.source_rect.map(|rect| ImageCrop {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: rect.h,
                }),
                cells_w: placement.cells_w,
                cells_h: placement.cells_h,
                z_index: placement.z_index,
                above_text: placement.above_text,
            };
            let Some(line) = grid.find_row_id(placement.row_id) else {
                continue;
            };
            let row = match placement.fixed_row {
                Some(row) => row as i64,
                None => line.0 as i64 + off,
            };
            images.push(InlineImage {
                id: placement.id,
                source_id: placement.source_id,
                row_id: placement.row_id,
                row: row.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                col: placement.col,
                width,
                height,
                data,
                z_index: placement.z_index,
                above_text: placement.above_text,
            });
            metas.push(meta);
            kept.push(placement);
        }
        self.placements = kept;
    }

    fn delete(&mut self, target: DeleteTarget, ctx: &KittyDeleteCtx) -> Vec<u32> {
        let free_data = target_frees_data(&target);
        let mut removed = Vec::new();
        match target {
            DeleteTarget::All | DeleteTarget::AllPlacements { .. } => {
                self.placements.clear();
                if free_data {
                    removed.extend(self.resources.keys().copied());
                    self.resources.clear();
                    self.bytes = 0;
                }
            }
            DeleteTarget::Image {
                image_id,
                placement_id,
                free_data,
            } => match placement_id {
                Some(client_id) => {
                    self.placements.retain(|placement| {
                        !(placement.image_id == image_id && placement.client_id == client_id)
                    });
                    if free_data
                        && !self
                            .placements
                            .iter()
                            .any(|placement| placement.image_id == image_id)
                        && self.remove_image(image_id).is_some()
                    {
                        removed.push(image_id);
                    }
                }
                None => {
                    if free_data {
                        if self.remove_image(image_id).is_some() {
                            removed.push(image_id);
                        }
                    } else {
                        self.placements
                            .retain(|placement| placement.image_id != image_id);
                    }
                }
            },
            DeleteTarget::NewestImage { .. } => {
                // 解析器保留 I/n 语法，但本 slice 不维护 image-number 索引。
            }
            DeleteTarget::Cursor { .. } => {
                self.placements.retain(|placement| {
                    !(placement.row_id == ctx.cursor_row_id
                        && kitty_span_contains(placement, ctx.cursor_col))
                });
                if free_data {
                    removed.extend(self.remove_unreferenced());
                }
            }
            DeleteTarget::Cell {
                x,
                y,
                z_index,
                free_data,
            } => {
                let row_id = y
                    .checked_sub(1)
                    .and_then(|row| ctx.viewport_row_ids.get(row as usize))
                    .copied();
                let col = x.saturating_sub(1);
                if let Some(row_id) = row_id {
                    self.placements.retain(|placement| {
                        if placement.row_id != row_id {
                            return true;
                        }
                        if z_index.is_some_and(|z| z != placement.z_index) {
                            return true;
                        }
                        !kitty_span_contains(placement, col)
                    });
                }
                if free_data {
                    removed.extend(self.remove_unreferenced());
                }
            }
            DeleteTarget::Column { x, .. } => {
                let col = x.saturating_sub(1);
                self.placements
                    .retain(|placement| !kitty_span_contains(placement, col));
                if free_data {
                    removed.extend(self.remove_unreferenced());
                }
            }
            DeleteTarget::Row { y, .. } => {
                if let Some(row_id) = y
                    .checked_sub(1)
                    .and_then(|row| ctx.viewport_row_ids.get(row as usize))
                    .copied()
                {
                    self.placements
                        .retain(|placement| placement.row_id != row_id);
                }
                if free_data {
                    removed.extend(self.remove_unreferenced());
                }
            }
            DeleteTarget::ZIndex { z_index, .. } => {
                self.placements
                    .retain(|placement| placement.z_index != z_index);
                if free_data {
                    removed.extend(self.remove_unreferenced());
                }
            }
            DeleteTarget::ImageRange {
                min_image_id,
                max_image_id,
                free_data,
            } => {
                if free_data {
                    let ids: Vec<u32> = self
                        .resources
                        .keys()
                        .copied()
                        .filter(|id| *id >= min_image_id && *id <= max_image_id)
                        .collect();
                    for id in ids {
                        if self.remove_image(id).is_some() {
                            removed.push(id);
                        }
                    }
                } else {
                    self.placements.retain(|placement| {
                        placement.image_id < min_image_id || placement.image_id > max_image_id
                    });
                }
            }
        }
        removed
    }
}

/// 一次删除/擦除命令需要的视口快照，避免在 retain 闭包里再借 `Term`。
struct KittyDeleteCtx {
    cursor_row_id: u64,
    cursor_col: u32,
    viewport_row_ids: Vec<u64>,
}

fn target_frees_data(target: &DeleteTarget) -> bool {
    match target {
        DeleteTarget::All => false,
        DeleteTarget::AllPlacements { free_data }
        | DeleteTarget::Image { free_data, .. }
        | DeleteTarget::NewestImage { free_data, .. }
        | DeleteTarget::Cursor { free_data }
        | DeleteTarget::Cell { free_data, .. }
        | DeleteTarget::Column { free_data, .. }
        | DeleteTarget::Row { free_data, .. }
        | DeleteTarget::ZIndex { free_data, .. }
        | DeleteTarget::ImageRange { free_data, .. } => *free_data,
    }
}

fn kitty_span_contains(placement: &KittyPlacement, col: u32) -> bool {
    let left = u32::from(placement.col);
    let right = left.saturating_add(u32::from(placement.cells_w.max(1)));
    col >= left && col < right
}

/// 由协议 `c/r` 与源尺寸推导目标 cell 矩形；0 表示按源像素/cell 尺寸推导，
/// 只有一边时按源宽高比补齐另一边。
fn kitty_cells(
    columns: u16,
    rows: u16,
    source_w: u32,
    source_h: u32,
    cell_width: u16,
    cell_height: u16,
) -> (u16, u16) {
    let cell_w = u64::from(cell_width.max(1));
    let cell_h = u64::from(cell_height.max(1));
    let source_w = u64::from(source_w.max(1));
    let source_h = u64::from(source_h.max(1));
    let mut columns = u64::from(columns);
    let mut rows = u64::from(rows);
    if columns == 0 && rows == 0 {
        columns = source_w.div_ceil(cell_w);
        rows = source_h.div_ceil(cell_h);
    } else if columns == 0 {
        let dest_w = rows.saturating_mul(cell_h).saturating_mul(source_w) / source_h;
        columns = dest_w.div_ceil(cell_w);
    } else if rows == 0 {
        let dest_h = columns.saturating_mul(cell_w).saturating_mul(source_h) / source_w;
        rows = dest_h.div_ceil(cell_h);
    }
    (
        columns.clamp(1, u64::from(u16::MAX)) as u16,
        rows.clamp(1, u64::from(u16::MAX)) as u16,
    )
}

impl Drop for Actor {
    fn drop(&mut self) {
        // actor 退出（Shutdown / ctrl 通道断开）时唤醒并结束 pty-writer，避免
        // 慢 shell 场景下 writer 永远等在 Condvar 上。
        self.write_queue.close();
        // 插件 transport：关掉 socket，阻塞在 read 的读线程随之 EOF 退出。
        // PTY：master 随 Actor 一起 drop（与接线前一致，不需要显式 close）。
        self.control.close();
    }
}

/// 前台切换后是否要清掉键盘协议。
///
/// 回到 shell 或旧前台 pgrp 已死（应用崩溃/被 kill）时通常要清；但如果新前台
/// 应用在同一批输出里已经自己声明了 flags（codex→git→codex 返回父 TUI），
/// 它自己的协议优先，不能反手清掉。
fn should_reset_foreground_keyboard(
    pgid: i32,
    shell_pgid: i32,
    owner_pgid: i32,
    prev_dead: bool,
) -> bool {
    // 回到 shell：一律清。chunk 的 pgrp 是读取时采样，子进程最后一批输出
    // 可能被标成 shell；无法可靠区分“shell 自己声明”与“子进程缓冲输出”，
    // 安全侧选择清掉，避免 shell 收到它没请求的增强按键序列。
    if pgid == shell_pgid {
        return true;
    }
    // 还没人声明过：沿用“旧 pgrp 已死”的判断（兼容无 flags 的场景）。
    if owner_pgid == 0 {
        return prev_dead;
    }
    // 声明者回到前台：codex→git→codex，保留它自己的 flags。
    if owner_pgid == pgid {
        return false;
    }
    // 声明者已经消失（codex 退出后回到 dsh/shell）：复位。
    (unsafe { libc::kill(-owner_pgid, 0) }) == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

impl Actor {
    /// 前台 pgrp 变化后，按 flags 的 owner 决定是否复位。
    /// 数据 chunk 路径在 feed 之后调用，保证“先处理旧应用最后输出，再复位”。
    fn foreground_changed(&mut self, pgid: i32, prev_dead: bool) {
        if pgid != self.shell_pgid && !prev_dead {
            return;
        }
        if should_reset_foreground_keyboard(
            pgid,
            self.shell_pgid,
            self.keyboard_owner_pgid,
            prev_dead,
        ) {
            self.keyboard_owner_pgid = 0;
            self.reset_foreground_keyboard();
        }
        if should_reset_foreground_keyboard(
            pgid,
            self.shell_pgid,
            self.pointer_owner_pgid,
            prev_dead,
        ) {
            self.pointer_owner_pgid = 0;
            self.reset_foreground_pointer_modes();
        }
    }

    fn run(mut self) {
        let pty = self.pty_rx.clone();
        let ctrl = self.ctrl_rx.clone();

        // 键盘/粘贴不再经过 actor：UI 直接推写 backlog，因此这里没有 input 分支。
        loop {
            if self.pty_closed {
                crossbeam_channel::select! {
                    recv(ctrl) -> msg => match msg {
                        Ok(c) => if !self.handle(c) { break },
                        Err(_) => break,
                    },
                }
            } else {
                crossbeam_channel::select! {
                    recv(ctrl) -> msg => match msg {
                        Ok(c) => if !self.handle(c) { break },
                        Err(_) => break,
                    },
                    recv(pty) -> msg => match msg {
                        // Sixel payload 分块到达时 feed 返回 false：没有新内容，
                        // 不应为每 32 KiB 图片数据触发一次整帧重绘。
                        Ok((b, chunk_pgid)) => {
                            let previous = self.current_pgid;
                            self.current_pgid = chunk_pgid;
                            let changed = chunk_pgid > 0 && chunk_pgid != previous;
                            if !b.is_empty() && self.feed(&b) {
                                self.wake.notify();
                            }
                            if changed {
                                let prev_dead = previous > 0
                                    && (unsafe { libc::kill(-previous, 0) }) == -1
                                    && std::io::Error::last_os_error().raw_os_error()
                                        == Some(libc::ESRCH);
                                self.foreground_changed(chunk_pgid, prev_dead);
                            }
                        },
                        Err(_) => self.pty_closed = true,
                    },
                }
            }
            self.store_cursor();
            // 每轮处理完刷新一次滚动快照：输出增长历史、用户滚动、搜索跳转、
            // resize 改变历史长度都会走到这里；一次 relaxed store 极便宜。
            self.sync_scroll();
        }
    }

    /// 把 actor 里的真实滚动状态发布给 UI 的无锁快照。
    #[inline]
    fn sync_scroll(&self) {
        self.scroll.store(
            pack_scroll(
                self.term.grid().display_offset(),
                self.term.grid().history_size(),
            ),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// actor 侧编码后的输入（鼠标上报等）写进 PTY；绝不能喂给 VT 解析器。
    ///
    /// 只做有界 backlog 的 O(1) push：慢 shell 时最多压 16 MiB，超过则丢弃新块
    /// 并计数/限频日志。actor 绝不在这里阻塞；键盘输入由 UI 直接推同一队列。
    fn write_input(&self, bytes: &[u8]) {
        if self.read_only.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Err(PushError::Full) = self.write_queue.push(bytes.to_vec()) {
            note_write_drop(&self.stats, bytes.len());
        }
    }

    /// 鼠标上报编码后的入队：press/release 按按键成对处理。
    ///
    /// 普通 press 在入队时预留 release 的槽位；roll/motion 仍按普通输入
    /// 处理（满时丢弃是安全的，下一次事件会带最新状态）。release 只在对应
    /// press 成功入队时才写入，因此队列满时不会出现孤立 release。
    fn write_mouse(&mut self, ev: MouseEvent, bytes: &[u8]) {
        if self.read_only.load(std::sync::atomic::Ordering::Relaxed) {
            self.note_mouse_skipped(ev);
            return;
        }
        let slot = ev.button.slot();
        if ev.expects_release() {
            let result = self.write_queue.push_mouse_press(bytes.to_vec());
            self.mouse_presses[slot] = Some(result.is_ok());
            if let Err(PushError::Full) = result {
                note_write_drop(&self.stats, bytes.len());
            }
        } else if ev.action == MouseAction::Release {
            let press_enqueued = self.mouse_presses[slot].take().unwrap_or(false);
            if let Err(PushError::Full) = self
                .write_queue
                .push_mouse_release(bytes.to_vec(), press_enqueued)
            {
                note_write_drop(&self.stats, bytes.len());
            }
        } else if let Err(PushError::Full) = self.write_queue.push(bytes.to_vec()) {
            note_write_drop(&self.stats, bytes.len());
        }
    }

    /// 鼠标事件被模式/Read Only 过滤：同步清理 press 配对状态与写队列预留。
    fn note_mouse_skipped(&mut self, ev: MouseEvent) {
        let slot = ev.button.slot();
        if ev.expects_release() {
            // press 没有进入写队列；它的 release 之后也必须丢弃。
            self.mouse_presses[slot] = Some(false);
        } else if ev.action == MouseAction::Release && self.mouse_presses[slot].take() == Some(true)
        {
            self.write_queue.cancel_mouse_release_reservation();
        }
    }

    /// 旁路扫描键盘协议 CSI；只在真正交给 vte 的字节上调用。
    ///
    /// - kitty set/push/pop/query：core 自己维护 current flags + 屏幕栈；
    /// - xterm XTMODKEYS：alacritty 的 vte Handler 只有空实现，core 自己记状态。
    fn scan_keyboard_modes(&mut self, bytes: &[u8]) -> Vec<KeyboardAction> {
        let mut actions = Vec::new();
        self.keyboard.feed(bytes, &mut actions);
        actions
    }

    /// 应用扫描器的状态更新/回包。回包在 vte 之后写，和旧实现一样保持输入
    /// 响应顺序：同一批字节里的 query 能立即得到答案。
    fn apply_keyboard_actions(&mut self, actions: Vec<KeyboardAction>) {
        for action in actions {
            match action {
                KeyboardAction::SetKeyboardFlags(flags) => {
                    if flags != 0 {
                        self.keyboard_owner_pgid = self.current_pgid;
                    }
                    self.keyboard_flags.store(flags, Ordering::Relaxed);
                }
                KeyboardAction::SetModifyOtherKeys(level) => {
                    if level != 0 {
                        self.keyboard_owner_pgid = self.current_pgid;
                    }
                    self.modify_other_keys.store(level, Ordering::Relaxed);
                }
                KeyboardAction::Reply(reply) => self.write_input(&reply),
            }
        }
    }

    #[inline]
    fn store_cursor(&self) {
        let c = self.term.grid().cursor.point;
        self.cursor_bits.store(
            ((c.line.0 as u64) << 32) | (c.column.0 as u64 & 0xffff),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// 解析一批 PTY 字节。返回 false 表示这批字节全是 Sixel 中间数据、
    /// 没有产生可见变化，调用方无需唤醒 UI。
    ///
    /// 先在 actor 线程过可选输出过滤器，再进入原来的 Sixel → IIP → Kitty →
    /// vte 管线。过滤器失败/panic/超限一律回退到**原始 bytes**，不丢字节。
    fn feed(&mut self, bytes: &[u8]) -> bool {
        // 会话录制抓**过滤器之前**的 PTY 原始字节：导出的文件就是终端收到的
        // 字节流本身（含 Sixel/IIP/Kitty 序列），不因显示管线而改写。
        self.recorder.record(bytes);
        let Some(filter) = self.output_filter.as_ref() else {
            return self.feed_filtered(bytes);
        };
        if bytes.is_empty() {
            return self.feed_filtered(bytes);
        }
        use std::sync::atomic::Ordering::Relaxed;
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| filter.0.filter(bytes)));
        self.stats.filter_calls.fetch_add(1, Relaxed);
        self.stats
            .filter_input_bytes
            .fetch_add(bytes.len() as u64, Relaxed);
        self.stats.filter_nanos.fetch_add(
            start.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            Relaxed,
        );
        match result {
            Ok(Some(output)) if output.len() <= MAX_OUTPUT_FILTER_BYTES => {
                self.stats
                    .filter_output_bytes
                    .fetch_add(output.len() as u64, Relaxed);
                self.feed_filtered(&output)
            }
            Ok(Some(output)) => {
                self.stats.filter_oversize.fetch_add(1, Relaxed);
                self.stats.filter_fallbacks.fetch_add(1, Relaxed);
                eprintln!(
                    "[output-filter] 输出 {} bytes 超过 {} 上限，原样放行 {} bytes",
                    output.len(),
                    MAX_OUTPUT_FILTER_BYTES,
                    bytes.len()
                );
                self.feed_filtered(bytes)
            }
            Ok(None) => {
                self.stats.filter_fallbacks.fetch_add(1, Relaxed);
                self.feed_filtered(bytes)
            }
            Err(_) => {
                self.stats.filter_panics.fetch_add(1, Relaxed);
                self.stats.filter_fallbacks.fetch_add(1, Relaxed);
                eprintln!(
                    "[output-filter] 过滤器 panic，原样放行 {} bytes",
                    bytes.len()
                );
                self.feed_filtered(bytes)
            }
        }
    }

    /// 原 PTY 解析管线（Sixel → IIP → Kitty → vte）。过滤器未启用时直接走这里。
    fn feed_filtered(&mut self, bytes: &[u8]) -> bool {
        let start = Instant::now();
        use std::sync::atomic::Ordering::Relaxed;
        let mode_before_bits = self.term.mode().bits();
        // 组合音标/ZWJ/VS 是零宽字符，alacritty 把它们挂到前一个格子上但**不标
        // damage**（见 Term::input 的 width == 0 分支）。如果它们单独成批到达，
        // 按脏行拉帧会永远看不到；这里检测到零宽码位就下一帧整屏重取。
        if has_zero_width_chars(bytes) {
            self.force_full = true;
            // 组合字符不产生 damage，必须整帧重取并扫描零宽表，才能发现它挂到哪一格。
            self.refresh_zerowidth = true;
        }

        // 先摘出 Sixel DCS：既避免图片字节进入网格，也避免 BEL 终止的
        // DCS 让 vte 卡在字符串状态吞掉后续输出。
        let decode_sixel = self.sixel_enabled.load(Ordering::Relaxed);
        let decode_iip = self.iip_enabled.load(Ordering::Relaxed);
        let filtered = self.sixel.feed(bytes, decode_sixel);
        let mut parsed = 0usize;
        let mut changed = false;
        if let Some(events) = filtered {
            for event in events {
                match event {
                    SixelEvent::Pass(chunk) => {
                        let (chunk_changed, chunk_parsed) = self.feed_iip(&chunk, decode_iip);
                        changed |= chunk_changed;
                        parsed += chunk_parsed;
                    }
                    SixelEvent::Image(image) => {
                        self.add_sixel_image(image);
                        // 图片把字节流分成两段，清屏序列不可能跨过它。
                        self.image_clear.tail.clear();
                        self.image_clear_split.tail.clear();
                        changed = true;
                    }
                }
            }
        } else {
            let (chunk_changed, chunk_parsed) = self.feed_iip(bytes, decode_iip);
            changed |= chunk_changed;
            parsed += chunk_parsed;
        }

        let mut mode_after = *self.term.mode();
        let mode_before = TermMode::from_bits_truncate(mode_before_bits);
        // 兼容常见的不完整退出序列：有的 TUI（如 dsh-tui 的
        // restoreTerminalMinimal）离开备用屏时只发 `?1000l`/`?1006l`，
        // 漏关当前生效的 1002/1003；残留的鼠标上报会让后续鼠标移动被
        // shell/readline 回显成 `^[[<35;48;10M` 这类可见乱码。离开备用屏
        // 且 SGR 编码被关闭、却仍有鼠标跟踪位残留时，按“关闭鼠标上报”处理。
        if mode_before.contains(TermMode::ALT_SCREEN)
            && !mode_after.contains(TermMode::ALT_SCREEN)
            && mode_before.contains(TermMode::SGR_MOUSE)
            && !mode_after.contains(TermMode::SGR_MOUSE)
            && mode_after.intersects(TermMode::MOUSE_MODE)
        {
            self.advance_vte(b"\x1b[?1002l\x1b[?1003l");
            mode_after = *self.term.mode();
            eprintln!("[mouse] 离开备用屏时复位残留鼠标模式");
        }
        if mode_after.bits() != mode_before.bits() {
            let pointer_active = |m: TermMode| {
                m.intersects(TermMode::MOUSE_MODE) || m.contains(TermMode::FOCUS_IN_OUT)
            };
            let before_pointer = pointer_active(mode_before);
            let after_pointer = pointer_active(mode_after);
            if !before_pointer && after_pointer {
                self.pointer_owner_pgid = self.current_pgid;
            } else if before_pointer && !after_pointer {
                self.pointer_owner_pgid = 0;
            }
            // 模式位变化即使没有画面 damage（例如仅开启/关闭鼠标上报）也要
            // 立即同步给 UI，否则悬停/点击仍按旧模式处理。
            self.mode_bits.store(mode_after.bits(), Relaxed);
        }
        if changed {
            // GNOME scroll-on-output：开启时任何输出都把视口拉回最新（即使已开启
            // scroll_on_output 的用户明确选择“输出即跟随”）。默认 false 时交给
            // alacritty：用户上滚后 `Grid::scroll_up` 会递增 display_offset，视图
            // 保持在原内容上，不会被新行抢走。
            if self.scroll_on_output {
                self.term.scroll_display(Scroll::Bottom);
            }
            self.store_cursor();
        }
        let nanos = start.elapsed().as_nanos() as u64;
        self.stats.bytes_parsed.fetch_add(parsed as u64, Relaxed);
        self.stats.parse_nanos.fetch_add(nanos, Relaxed);
        self.stats.parse_batches.fetch_add(1, Relaxed);
        if changed {
            self.stats.wakeups.fetch_add(1, Relaxed);
        }
        changed
    }

    /// 二级过滤：从 Sixel 放行的普通字节里再摘出 `OSC 1337;File=`。
    ///
    /// 返回 `(是否有可见变化, 真正交给 vte 的字节数)`；`Pass`/`Image` 事件
    /// 严格按输入顺序处理，保证图片锚点就是该序列结束时的光标。
    fn feed_iip(&mut self, bytes: &[u8], decode: bool) -> (bool, usize) {
        let Some(events) = self.iip.feed(bytes, decode) else {
            // None = 本段没有 IIP；原始字节直接交给 Kitty APC 过滤 + vte。
            return self.process_vte_chunk(bytes);
        };
        let mut changed = false;
        let mut parsed = 0usize;
        for event in events {
            match event {
                IipEvent::Pass(chunk) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let (chunk_changed, chunk_parsed) = self.process_vte_chunk(&chunk);
                    changed |= chunk_changed;
                    parsed += chunk_parsed;
                }
                IipEvent::Image(image) => {
                    self.add_iip_image(image);
                    // 图片把字节流分成两段，清屏序列不可能跨过它。
                    self.image_clear.tail.clear();
                    self.image_clear_split.tail.clear();
                    changed = true;
                }
                IipEvent::Ignored(notice) => {
                    // 非内联图（inline 缺省/0）：序列已吞掉，不产生帧变化；
                    // 只上报语义事件，UI 负责日志/状态提示且可自行限流。
                    self.events.send(CoreEvent::IipIgnored(notice));
                }
            }
        }
        (changed, parsed)
    }

    /// 回应 XTWINOPS：`CSI 16 t` 单元格像素、`CSI 14 t` 窗口像素。
    ///
    /// dsh-tui 等 TUI 用这两个查询决定图像编码分辨率；不回就只能用 8×16
    /// 默认值，图片会明显低清。响应格式与 xterm 一致：`CSI 6;h;w t` /
    /// `CSI 4;h;w t`。
    fn scan_pixel_size_queries(&mut self, bytes: &[u8]) {
        let mut buf = Vec::with_capacity(self.query_tail.len() + bytes.len());
        buf.extend_from_slice(&self.query_tail);
        buf.extend_from_slice(bytes);
        let mut i = 0;
        while i + 2 < buf.len() {
            if buf[i] == 0x1b && buf[i + 1] == b'[' {
                let mut j = i + 2;
                while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                    j += 1;
                }
                if j < buf.len() && buf[j] == b't' {
                    let param = std::str::from_utf8(&buf[i + 2..j]).unwrap_or("");
                    let (code, reply_h, reply_w) = match param {
                        "16" => (6, self.cell_height.max(1), self.cell_width.max(1)),
                        "14" => (
                            4,
                            self.size
                                .rows
                                .saturating_mul(self.cell_height.max(1) as usize)
                                .min(u16::MAX as usize) as u16,
                            self.size
                                .cols
                                .saturating_mul(self.cell_width.max(1) as usize)
                                .min(u16::MAX as usize) as u16,
                        ),
                        _ => {
                            i = j + 1;
                            continue;
                        }
                    };
                    let reply = format!("\x1b[{code};{reply_h};{reply_w}t");
                    let len = reply.len();
                    if let Err(PushError::Full) = self.write_queue.push(reply.into_bytes()) {
                        note_write_drop(&self.stats, len);
                    }
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        }
        let keep = 24.min(buf.len());
        self.query_tail.clear();
        if keep > 0 {
            self.query_tail.extend_from_slice(&buf[buf.len() - keep..]);
        }
    }

    /// Kitty APC 三级过滤：APC 解析成图片命令，其余字节按原顺序走
    /// XTWINOPS/OSC/键盘/vte。
    ///
    /// 返回 `(是否有可见变化, 真正交给 vte 的字节数)`。Kitty APC 本身不再
    /// 计入 `bytes_parsed`。
    fn process_vte_chunk(&mut self, chunk: &[u8]) -> (bool, usize) {
        if chunk.is_empty() {
            return (false, 0);
        }
        // 必须在 kitty.feed 之前算：clear 之后的 transmit 一旦先被 parser
        // 登记进 image index，等 actor 处理到 clear 再 reset 就会与
        // KittyStore 分叉（后续 place ENOENT 或清屏后图片复活）。
        let cuts = self.image_clear_split.feed(chunk);
        if !self.kitty.has_partial_sequence() && !chunk.contains(&0x1b) {
            // 无 ESC => 本块不可能出现 Kitty APC；clear 仍由
            // process_vte_bytes 里的 ImageClearScanner 处理。
            self.process_vte_bytes(chunk);
            return (true, chunk.len());
        }
        if cuts.is_empty() {
            let events = self.kitty.feed(chunk);
            return self.process_kitty_events(events);
        }
        let mut changed = false;
        let mut parsed = 0usize;
        let mut start = 0usize;
        for cut in cuts {
            if cut <= start || cut > chunk.len() {
                continue;
            }
            let (piece_changed, piece_parsed) = self.process_kitty_segment(&chunk[start..cut]);
            changed |= piece_changed;
            parsed += piece_parsed;
            start = cut;
        }
        if start < chunk.len() {
            let (piece_changed, piece_parsed) = self.process_kitty_segment(&chunk[start..]);
            changed |= piece_changed;
            parsed += piece_parsed;
        }
        (changed, parsed)
    }

    fn process_kitty_segment(&mut self, segment: &[u8]) -> (bool, usize) {
        let events = self.kitty.feed(segment);
        self.process_kitty_events(events)
    }

    fn process_kitty_events(&mut self, events: Vec<KittyEvent>) -> (bool, usize) {
        let mut changed = false;
        let mut parsed = 0usize;
        for event in events {
            match event {
                KittyEvent::Pass(bytes) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    changed = true;
                    parsed += bytes.len();
                    self.process_vte_bytes(&bytes);
                }
                KittyEvent::Command(command) => {
                    changed |= self.handle_kitty_command(command);
                }
                KittyEvent::Error(error) => {
                    self.handle_kitty_error(error);
                }
            }
        }
        (changed, parsed)
    }

    /// 按 OSC 4/10/11/12 序列边界切段：每个 query 必须返回它当时的 Term
    /// 颜色，不能等整批字节解析完再 flush（否则同批后到的 set 会改写答案）。
    fn process_vte_bytes(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let cuts = self.color_queries.feed(chunk);
        if cuts.is_empty() {
            self.process_vte_segment(chunk);
            return;
        }
        let mut start = 0usize;
        for cut in cuts {
            if cut <= start || cut > chunk.len() {
                continue;
            }
            self.process_vte_segment(&chunk[start..cut]);
            start = cut;
        }
        if start < chunk.len() {
            self.process_vte_segment(&chunk[start..]);
        }
    }

    /// 通知扫描/清屏检测/键盘协议扫描/vte 解析都只处理真正交给 vte 的字节。
    fn process_vte_segment(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.scan_pixel_size_queries(chunk);
        let full_clear = self.image_clear.feed(chunk);
        let had_ech = !self.image_clear.ech.is_empty();
        if full_clear {
            // 2J/3J、备用屏切换、RIS 会清空整屏：所有协议的内联图片都要清。
            self.clear_all_images();
        }
        let mut notif_events = Vec::new();
        self.osc.feed(chunk, &mut notif_events);
        for event in notif_events {
            self.events.send(event);
        }
        let keyboard_actions = self.scan_keyboard_modes(chunk);
        self.advance_vte(chunk);
        // 颜色查询按 OSC 序列切段，段后立即回包：同一批字节里，query 之后
        // 的 set 不能改写 query 的返回值。
        self.flush_color_requests();
        let cursor = self.term.grid().cursor.point;
        // ECH 已经过 vte。alacritty 的 ECH 从光标列开始向右擦、光标不移动；
        // 常见 TUI 一次性发出 `CUP -> ECH`，此时 chunk 末尾光标仍指向被擦区域
        // 左端。按「光标列 + 参数宽度」取矩形，不能取光标左侧（会擦错一格、
        // 漏掉贴左边缘的图片）。
        let samples = self.image_clear.ech.clone();
        if had_ech && !full_clear {
            let grid = self.term.grid();
            let off = grid.display_offset() as i64;
            for erase in samples.into_iter().rev() {
                let (start, end) = ech_erase_range(cursor.column.0, erase, self.term.columns());
                if start >= end {
                    continue;
                }
                self.images.erase_viewport_rectangle(
                    grid,
                    cursor.line.0 as i64 + off,
                    start,
                    end,
                    off as usize,
                    self.term.columns(),
                    self.term.screen_lines(),
                    self.cell_width,
                    self.cell_height,
                );
                // 同一 chunk 中连续的 ECH 都作用于同一光标位置。
            }
        }
        self.apply_keyboard_actions(keyboard_actions);
    }

    fn store_grid_lines(&self) {
        let hist = self.term.grid().history_size() as u64;
        let total = self.term.grid().total_lines() as u64 & 0xffff_ffff;
        self.grid_lines
            .store((hist << 32) | total, std::sync::atomic::Ordering::Relaxed);
    }

    /// 回写本批字节里积压的 OSC 4/10/11/12 查询。
    ///
    /// 解析顺序：`Term.colors()[index]`（OSC 4/10/11/12 设置过的运行时颜色）
    /// 优先，缺省回退到当前主题 [`Palette`]。Term 是唯一的真相源，所以
    /// `OSC 104/110/111/112` 复位后自然回到主题色，无需额外状态。
    fn flush_color_requests(&mut self) {
        let pending: Vec<(usize, ColorReply)> = {
            let mut queue = self.pending_colors.lock();
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut *queue)
        };
        let palette = self.palette.read();
        let colors = self.term.colors();
        for (index, format) in pending {
            let rgb = match (index < COLOR_COUNT).then(|| colors[index]).flatten() {
                Some(rgb) => rgb,
                None => match palette.at(index) {
                    Some(v) => Rgb {
                        r: (v >> 16) as u8,
                        g: (v >> 8) as u8,
                        b: v as u8,
                    },
                    None => continue,
                },
            };
            let reply = format(rgb);
            self.write_input(reply.as_bytes());
        }
    }

    /// 把字节交给 vte，并刷新 grid 行数诊断快照（RowId 锚点不再需要 xtervo
    /// 侧累计滚动行数）。
    fn advance_vte(&mut self, chunk: &[u8]) {
        advance_and_publish_grid_lines(
            &mut self.term,
            &mut self.processor,
            Some(&self.grid_lines),
            chunk,
        );
    }

    /// 处理一条 Kitty 图形命令。返回是否产生可见变化。
    fn handle_kitty_command(&mut self, command: KittyCommand) -> bool {
        match command {
            KittyCommand::Response(bytes) => {
                self.write_input(&bytes);
                false
            }
            KittyCommand::Transmit(transmit) => {
                let image_id = transmit.image.id;
                let (evicted, stored) = self.kitty_store.insert(transmit);
                for id in evicted {
                    self.kitty.forget_image(id);
                }
                if !stored {
                    // 资源预算拒绝：让解析器的 image 索引一起失效，后续 a=p
                    // 会得到 ENOENT，客户端可重传。
                    self.kitty.forget_image(image_id);
                    log::debug!("kitty: image {image_id} rejected by image budget");
                }
                stored
            }
            KittyCommand::Place(place) => self.handle_kitty_place(place),
            KittyCommand::Delete(delete) => self.handle_kitty_delete(delete),
        }
    }

    fn handle_kitty_place(&mut self, place: PlacementCommand) -> bool {
        let cursor_movement = place.cursor_movement;
        let (cursor, row_id, cols) = {
            let grid = self.term.grid();
            let cursor = grid.cursor.point;
            (cursor, grid.row_id(cursor.line), self.term.columns())
        };
        let Some((cells_w, cells_h)) = self.kitty_store.place(
            place,
            cursor,
            row_id,
            cols,
            self.cell_width,
            self.cell_height,
        ) else {
            log::debug!("kitty: placement for unknown/evicted image ignored");
            return false;
        };
        if cursor_movement == CursorMovement::Move {
            self.move_kitty_cursor(cursor, cells_w, cells_h);
        }
        true
    }

    /// Kitty 默认 `C=0`：放置后光标右移 columns、下移 rows。`C=1` 由调用方
    /// 直接跳过。越界按屏幕边界截断（协议对越界位置未定义）。
    fn move_kitty_cursor(&mut self, cursor: Point, cells_w: u16, cells_h: u16) {
        let rows = self.term.screen_lines().saturating_sub(1) as i32;
        let cols = self.term.columns().saturating_sub(1) as i32;
        let line = (cursor.line.0 + i32::from(cells_h)).clamp(0, rows);
        let col = (cursor.column.0 as i32 + i32::from(cells_w)).clamp(0, cols);
        let seq = format!("\x1b[{};{}H", line + 1, col + 1);
        // 直接喂 vte；不经过图片清屏扫描器，避免移动光标被误判成擦图。
        self.advance_vte(seq.as_bytes());
    }

    fn handle_kitty_delete(&mut self, delete: DeleteCommand) -> bool {
        let ctx = {
            let grid = self.term.grid();
            let cursor = grid.cursor.point;
            let display_offset = grid.display_offset();
            let rows = self.term.screen_lines();
            let mut viewport_row_ids = Vec::with_capacity(rows);
            for row in 0..rows {
                viewport_row_ids.push(grid.row_id(Line(row as i32 - display_offset as i32)));
            }
            KittyDeleteCtx {
                cursor_row_id: grid.row_id(cursor.line),
                cursor_col: cursor.column.0 as u32,
                viewport_row_ids,
            }
        };
        for id in self.kitty_store.delete(delete.target, &ctx) {
            self.kitty.forget_image(id);
        }
        true
    }

    fn handle_kitty_error(&mut self, error: KittyError) {
        if let Some(response) = error.response {
            self.write_input(&response);
        }
        log::debug!(
            "kitty: {}:{} image={:?} placement={:?}",
            error.code.as_str(),
            error.detail,
            error.image_id,
            error.placement_id
        );
    }

    fn clear_all_images(&mut self) {
        self.images.clear();
        self.kitty_store.clear();
        self.kitty.reset();
    }

    /// 把一张 Sixel 图片锚定到**当前**光标（可能刚解析完同一 chunk 里图片
    /// 之前的位置控制序列，因此必须逐个事件读取，不能等整批结束）。
    ///
    /// 锚点是光标所在 grid 行的稳定 RowId，而不是易变的行号。
    fn add_sixel_image(&mut self, image: SixelImage) {
        if !self.sixel_enabled.load(Ordering::Relaxed) {
            return;
        }
        let grid = self.term.grid();
        let cursor = grid.cursor.point;
        let row_id = grid.row_id(cursor.line);
        let display_offset = grid.display_offset();
        let cols = self.term.columns();
        self.images.push(
            ImageKind::Sixel,
            image,
            cursor,
            row_id,
            display_offset,
            self.sixel_scrolling,
            cols,
        );
    }

    /// IIP 图片与 Sixel 共用锚点/滚动/store 预算，只是解码来源不同。
    fn add_iip_image(&mut self, image: IipImage) {
        if !self.iip_enabled.load(Ordering::Relaxed) {
            return;
        }
        let grid = self.term.grid();
        let cursor = grid.cursor.point;
        let row_id = grid.row_id(cursor.line);
        let display_offset = grid.display_offset();
        let cols = self.term.columns();
        self.images.push_rgba(
            ImageKind::Iip,
            image.width,
            image.height,
            image.rgba,
            cursor,
            row_id,
            display_offset,
            self.sixel_scrolling,
            cols,
        );
    }

    fn viewport_point(&self, line: u16, col: u16) -> Point {
        let offset = self.term.grid().display_offset() as i32;
        let rows = self.term.screen_lines() as i32;
        let cols = self.term.columns();
        let line = (line as i32).min(rows - 1);
        let col = (col as usize).min(cols.saturating_sub(1));
        Point::new(Line(line - offset), Column(col))
    }

    /// (line, col) 所在 Unicode 词的起止格（同一行内，Simple 选区语义：end 含该格）。
    ///
    /// 词边界用 `unicode-segmentation`（UAX#29）在整行文本上算，再把字符簇映射
    /// 回列号：宽字符占两列、零宽组合字符并到基字符，避免按 `char` 直接切列。
    /// 返回 None 表示点在空白上（调用方清空选区）。
    fn word_range(&self, point: Point) -> Option<(Point, Point)> {
        let cols = self.term.columns();
        if cols == 0 {
            return None;
        }
        let row = &self.term.grid()[point.line];
        let mut text = String::new();
        // (字符簇起始 byte offset, 起始列, 占几列)
        let mut spans: Vec<(usize, usize, usize)> = Vec::new();
        for c in 0..cols {
            let cell = &row[Column(c)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let byte = text.len();
            text.push(cell.c);
            if let Some(zw) = cell.zerowidth() {
                for ch in zw {
                    text.push(*ch);
                }
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            spans.push((byte, c, width));
        }
        let hit = spans
            .iter()
            .position(|(_, start, width)| (*start..start + width).contains(&point.column.0))?;
        let byte_hit = spans[hit].0;

        let mut seg_start = 0;
        let (seg_start, seg_end, seg_text) = text.split_word_bounds().find_map(|part| {
            let start = seg_start;
            let end = start + part.len();
            seg_start = end;
            (start..end)
                .contains(&byte_hit)
                .then_some((start, end, part))
        })?;
        if seg_text.chars().all(char::is_whitespace) {
            return None;
        }
        // 落在该段内的字符簇（宽字符只取基格，选区向右包含整格）。
        let first = spans
            .iter()
            .position(|(byte, _, _)| *byte >= seg_start && *byte < seg_end)?;
        let last = spans
            .iter()
            .rposition(|(byte, _, _)| *byte >= seg_start && *byte < seg_end)?;
        Some((
            Point::new(point.line, Column(spans[first].1)),
            Point::new(point.line, Column(spans[last].1)),
        ))
    }

    fn search(
        &mut self,
        query: &str,
        forward: bool,
        options: SearchOptions,
    ) -> Result<Option<SearchHit>, String> {
        if query.is_empty() {
            self.search_span = None;
            self.wake.notify();
            return Ok(None);
        }
        // 非法 regex 必须把错误交回 UI，而不是静默返回 None（否则看起来像“没命中”）。
        let mut regex = match RegexSearch::new(&search_pattern(query, options)) {
            Ok(regex) => regex,
            Err(e) => {
                self.search_span = None;
                self.wake.notify();
                return Err(format!("invalid regex: {e}"));
            }
        };
        let direction = if forward {
            Direction::Right
        } else {
            Direction::Left
        };
        let offset = self.term.grid().display_offset() as i32;
        let origin = match self.search_span {
            Some(span) => {
                let point = if forward {
                    Point::new(
                        Line(span.end_line as i32 - offset),
                        Column(span.end_col as usize),
                    )
                } else {
                    Point::new(
                        Line(span.start_line as i32 - offset),
                        Column(span.start_col as usize),
                    )
                };
                step_search_point(&self.term, point, forward)
            }
            None => self.term.grid().cursor.point,
        };

        let Some(found) = self
            .term
            .search_next(&mut regex, origin, direction, Side::Left, None)
        else {
            return Ok(None);
        };
        // 计数与命中在同一次 actor 请求里做完：扫的是 alacritty grid，
        // 不是 UI 帧；失败/空查询不会走到这里。
        let (index, total) = count_search_matches(&self.term, &mut regex, &found);
        let (start, end) = (*found.start(), *found.end());

        // 命中不在视口内就滚动过去
        let rows = self.term.screen_lines() as i32;
        let mut line = start.line.0 + self.term.grid().display_offset() as i32;
        if line < 0 {
            self.term.scroll_display(Scroll::Delta(-line));
        } else if line >= rows {
            self.term.scroll_display(Scroll::Delta(-(line - rows + 1)));
        }
        let offset = self.term.grid().display_offset() as i32;
        line = start.line.0 + offset;
        if !(0..rows).contains(&line) {
            return Ok(None);
        }

        let end_line = (end.line.0 + offset).clamp(0, rows - 1) as u16;
        let span = Span {
            start_line: line as u16,
            start_col: start.column.0 as u16,
            end_line,
            end_col: end.column.0 as u16,
        };
        self.search_span = Some(span);
        self.wake.notify();
        Ok(Some(SearchHit {
            line: span.start_line,
            start_col: span.start_col,
            end_col: span.end_col,
            index,
            total,
        }))
    }

    /// 复位终端状态（RIS）。`clear_scrollback` 为 true 时再显式清一次回滚。
    fn reset(&mut self, clear_scrollback: bool) {
        // alacritty 的 Handler::reset_state() 会清屏、清回滚，并重置模式/光标/
        // 字符集/滚动区/标题栈等，等价于 RIS。
        self.term.reset_state();
        if clear_scrollback {
            self.term.clear_screen(ClearMode::Saved);
        }
        self.term.selection = None;
        self.sel_anchor = None;
        self.search_span = None;
        self.clear_all_images();
        self.force_full = true;
        self.refresh_zerowidth = false;
        // RIS 同样复位 kitty 键盘栈与 xterm modifyOtherKeys。
        self.keyboard.reset();
        use std::sync::atomic::Ordering::Relaxed;
        self.keyboard_flags.store(0, Relaxed);
        self.modify_other_keys.store(0, Relaxed);
        self.pointer_owner_pgid = 0;
        self.mode_bits.store(self.term.mode().bits(), Relaxed);
        self.store_cursor();
        self.sync_scroll();
        self.wake.notify();
    }

    /// 前台命令退出/切换：应用崩溃或被 kill 时不会发 `CSI < u` 或关闭
    /// modifyOtherKeys，留下的增强键盘状态会让 shell 把后续按键回显成
    /// `9;5:3u`/`7;129u` 这类可见乱码。回到 shell 前台时一并复位。
    fn reset_foreground_keyboard(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let had_flags = self.keyboard_flags.load(Relaxed) != 0;
        let had_modify = self.modify_other_keys.load(Relaxed) != 0;
        self.keyboard.reset();
        self.keyboard_flags.store(0, Relaxed);
        self.modify_other_keys.store(0, Relaxed);
        if had_flags || had_modify {
            eprintln!(
                "[keyboard] 前台进程变化：复位 kitty flags={} modifyOtherKeys={}",
                u8::from(had_flags),
                u8::from(had_modify)
            );
        }
    }

    /// 前台命令退出/切换：崩溃/被 kill 的 TUI 常忘记发送 1000/1002/1003/
    /// 1005/1006/1004 关闭序列；若残留鼠标上报，后续鼠标移动会被 shell
    /// 回显成 `^[[<35;48;10M` 这类可见乱码，因此在 owner 消失或回到 shell
    /// 时复位这些 DEC 私有模式（等价于应用自己发送 disable 序列）。
    fn reset_foreground_pointer_modes(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let mode = self.term.mode();
        let had_mouse = mode.intersects(TermMode::MOUSE_MODE);
        let had_focus = mode.contains(TermMode::FOCUS_IN_OUT);
        if !had_mouse && !had_focus {
            return;
        }
        self.advance_vte(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l");
        self.mode_bits.store(self.term.mode().bits(), Relaxed);
        eprintln!(
            "[mouse] 前台进程变化：复位 mouse={} focus={}",
            u8::from(had_mouse),
            u8::from(had_focus)
        );
    }

    /// 全部内容（回滚 + 视口）转成文本；末尾补一个换行（与常见抓取工具一致）。
    fn contents(&self) -> String {
        let text = self.term.bounds_to_string(
            Point::new(self.term.topmost_line(), Column(0)),
            Point::new(self.term.bottommost_line(), self.term.last_column()),
        );
        let text = text.trim_end();
        if text.is_empty() {
            String::new()
        } else {
            format!("{text}\n")
        }
    }

    fn handle(&mut self, ctrl: Ctrl) -> bool {
        match ctrl {
            Ctrl::Pull {
                id,
                mut frame,
                force_full,
            } => {
                // 上一帧超时后必须整屏重取：迟到的 Pull 可能已经消费了 damage。
                if force_full {
                    self.force_full = true;
                }
                self.fill(&mut frame);
                // UI 正在等这一帧；先发布同一时刻的滚动快照，避免 UI 拿到帧后
                // 读到上一轮的 offset（滚动条会滞后一帧）。容量 1，不会堆积。
                self.sync_scroll();
                let mut frame = frame;
                loop {
                    match self.pull_tx.try_send((id, frame)) {
                        Ok(()) => break,
                        Err(TrySendError::Full(returned)) => {
                            // UI 拉帧超时后旧响应还占着容量 1；丢弃旧帧，保留最新帧。
                            frame = returned.1;
                            let _ = self.pull_rx.try_recv();
                            self.stats
                                .pull_stale_responses
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        // UI 已退出：没人收帧，直接丢弃，绝不在 actor 里阻塞。
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                }
                true
            }
            Ctrl::Scroll(lines) => {
                if lines != 0 {
                    // 不能把 UI 传来的任意 i32 直接交给 `Grid::scroll_display`：
                    // 上游是 `display_offset as i32 + count`，大 delta（触摸板/
                    // 滚动条拖拽/测试的 i32::MAX）会 i32 溢出 panic。这里先按
                    // i64 夹到 [0, history]，再只发真正需要的 delta。
                    let current = self.term.grid().display_offset();
                    let history = self.term.grid().history_size();
                    let target = (current as i64 + lines as i64).clamp(0, history as i64);
                    let delta =
                        (target - current as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                    if delta != 0 {
                        self.term.scroll_display(Scroll::Delta(delta));
                        self.wake.notify();
                    }
                }
                true
            }
            Ctrl::ScrollTo(offset) => {
                let current = self.term.grid().display_offset() as i64;
                let target = offset.min(self.term.grid().history_size()) as i64;
                let delta = (target - current).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                if delta != 0 {
                    self.term.scroll_display(Scroll::Delta(delta));
                    self.wake.notify();
                }
                true
            }
            Ctrl::SetScrollOnOutput(enabled) => {
                self.scroll_on_output = enabled;
                true
            }
            Ctrl::SetSixel(enabled) => {
                self.sixel_enabled.store(enabled, Ordering::Relaxed);
                if !enabled {
                    // 关闭后已有 Sixel 立即清除；IIP 图片不受影响。
                    self.images.clear_kind(ImageKind::Sixel);
                }
                self.wake.notify();
                true
            }
            Ctrl::SetSixelScrolling(scrolling) => {
                self.sixel_scrolling = scrolling;
                let grid = self.term.grid();
                let offset = grid.display_offset();
                self.images.set_scrolling(scrolling, grid, offset);
                self.wake.notify();
                true
            }
            Ctrl::SetScrollback(lines) => {
                let lines = lines.clamp(1, 1_000_000);
                if self.term_config.scrolling_history != lines {
                    self.term_config.scrolling_history = lines;
                    self.term.set_options(self.term_config.clone());
                    self.store_grid_lines();
                    self.force_full = true;
                    self.wake.notify();
                }
                true
            }
            Ctrl::SetIip(enabled) => {
                self.iip_enabled.store(enabled, Ordering::Relaxed);
                if !enabled {
                    // 只清 IIP；Sixel 与 DA1 宣告保持不变。
                    self.images.clear_kind(ImageKind::Iip);
                }
                self.wake.notify();
                true
            }
            Ctrl::SetCellSize { width, height } => {
                self.cell_width = width.max(1);
                self.cell_height = height.max(1);
                self.kitty_store
                    .retune_cells(self.cell_width, self.cell_height);
                self.iip.set_cell_size(width, height);
                true
            }
            Ctrl::SelectionStart { line, col } => {
                let point = self.viewport_point(line, col);
                self.sel_anchor = Some(point);
                self.term.selection =
                    Some(Selection::new(SelectionType::Simple, point, Side::Left));
                self.wake.notify();
                true
            }
            Ctrl::SelectionExtend { line, col } => {
                let point = self.viewport_point(line, col);
                let anchor = *self.sel_anchor.get_or_insert(point);
                // 选区两端都用「包含该格」的 side：起点固定 Side::Left、终点固定 Side::Right，
                // 谁先谁后由坐标决定。alacritty 的 to_range 在「起点是 Right / 终点是 Left」时
                // 会把两端各内缩一格——若按拖动方向固定传 Right，反向拖选会同时丢掉行首和锚点格，
                // 最左边的字母就永远选不上。
                let (start, end) = if point <= anchor {
                    (point, anchor)
                } else {
                    (anchor, point)
                };
                let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
                if start != end {
                    sel.update(end, Side::Right);
                }
                self.term.selection = Some(sel);
                self.wake.notify();
                true
            }
            Ctrl::SelectionClear => {
                self.sel_anchor = None;
                if self.term.selection.is_some() {
                    self.term.selection = None;
                    self.wake.notify();
                }
                true
            }
            Ctrl::Mouse(ev) => {
                // 门禁在 actor 里：UI 可能因为模式刚变化而多转发一次，
                // 这里以解析器最新的模式为准，未启用则静默丢弃（不写 PTY）。
                if let Some(bytes) = mouse::encode(ev, *self.term.mode()) {
                    self.write_mouse(ev, &bytes);
                } else {
                    // 被模式过滤：同步 press 配对状态与预留，避免之后出现
                    // 没有 press 的 release 或永久占用写队列容量。
                    self.note_mouse_skipped(ev);
                }
                true
            }
            Ctrl::SelectLine(line) => {
                let rows = self.term.screen_lines();
                let cols = self.term.columns();
                if line < 0 || line as usize >= rows || cols == 0 {
                    return true;
                }
                let offset = self.term.grid().display_offset() as i32;
                let grid_line = Line(line - offset);
                // 行尾空白不纳入选区：从后往前找最后一个非空格。
                let mut end_col = 0usize;
                {
                    let row = &self.term.grid()[grid_line];
                    for c in 0..cols {
                        if row[Column(c)].c != ' ' {
                            end_col = c;
                        }
                    }
                }
                let start = Point::new(grid_line, Column(0));
                let end = Point::new(grid_line, Column(end_col));
                let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
                if start != end {
                    sel.update(end, Side::Right);
                }
                self.term.selection = Some(sel);
                self.sel_anchor = Some(start);
                // 选区高亮要立刻重绘
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::SelectWord { line, col } => {
                let point = self.viewport_point(line, col);
                match self.word_range(point) {
                    Some((start, end)) => {
                        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
                        // 单字符词 start == end：仍要更新 end 的 side，否则被判定为空选区。
                        sel.update(end, Side::Right);
                        self.term.selection = Some(sel);
                        self.sel_anchor = Some(start);
                    }
                    // 双击空白 = 取消选区，避免旧高亮留在屏幕上。
                    None => {
                        self.term.selection = None;
                        self.sel_anchor = None;
                    }
                }
                // 选区高亮要立刻重绘
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::ClearSelection => {
                self.term.selection = None;
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::SelectAll => {
                let rows = self.term.screen_lines();
                let cols = self.term.columns();
                if rows == 0 || cols == 0 {
                    return true;
                }
                // 视口坐标 → 网格坐标（滚动历史可见时 display_offset != 0）
                let offset = self.term.grid().display_offset() as i32;
                let start = Point::new(Line(-offset), Column(0));
                let end = Point::new(Line(rows as i32 - 1 - offset), Column(cols - 1));
                let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
                if start != end {
                    sel.update(end, Side::Right);
                }
                self.term.selection = Some(sel);
                self.sel_anchor = Some(start);
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::ClearScreen => {
                // All = 清屏，Saved = 清回滚；两刀下去等价于终端里的 Clear
                self.term.clear_screen(ClearMode::All);
                self.term.clear_screen(ClearMode::Saved);
                self.store_grid_lines();
                self.term.selection = None;
                self.sel_anchor = None;
                self.clear_all_images();
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::Reset => {
                self.reset(false);
                true
            }
            Ctrl::ResetAndClear => {
                self.reset(true);
                true
            }
            Ctrl::ImageRgba { source_id, reply } => {
                let value = self
                    .images
                    .images
                    .iter()
                    .find(|image| image.source_id == source_id)
                    .map(|image| (image.width, image.height, image.data.clone()))
                    .or_else(|| self.kitty_store.resource_by_source(source_id));
                let _ = reply.send(value);
                true
            }
            Ctrl::CopySelection(reply) => {
                let text = self.term.selection_to_string().filter(|s| !s.is_empty());
                let _ = reply.send(text);
                true
            }
            Ctrl::SearchClear => {
                self.search_span = None;
                self.wake.notify();
                true
            }
            Ctrl::Search {
                query,
                forward,
                options,
                reply,
            } => {
                let hit = self.search(&query, forward, options);
                let _ = reply.send(hit);
                true
            }
            Ctrl::Contents(reply) => {
                let _ = reply.send(Some(self.contents()));
                true
            }
            Ctrl::ExportScrollback {
                history_limit,
                max_cells,
                reply,
            } => {
                // 纯读 grid，不消费 damage；导出本身不改变任何终端状态。
                // 预算是会话级的，历史行数必须按 actor 当前实际的 Term 尺寸裁剪。
                let _ = reply.send(capture_scrollback_with_cells(
                    &self.term,
                    history_limit,
                    max_cells,
                ));
                true
            }
            Ctrl::RestoreScrollback { snapshot, reply } => {
                let result = restore_scrollback(&mut self.term, &snapshot);
                if result.is_ok() {
                    // grid 是恢复函数直接写的，actor 必须强制下一次整屏重取；
                    // 同时刷新所有无锁快照，避免 UI 短暂读到旧光标/历史行数。
                    self.force_full = true;
                    self.search_span = None;
                    self.store_cursor();
                    self.store_grid_lines();
                    self.sync_scroll();
                    self.wake.notify();
                }
                let _ = reply.send(result);
                true
            }
            Ctrl::SetTheme(palette) => {
                *self.palette.write() = palette;
                self.force_full = true;
                self.wake.notify();
                true
            }
            Ctrl::Resize { cols, rows } => {
                self.size = GridSize::new(cols as usize, rows as usize);
                self.term.resize(self.size);
                self.kitty_store
                    .retune_cells(self.cell_width, self.cell_height);
                self.store_grid_lines();
                self.control
                    .resize(cols, rows, self.cell_width, self.cell_height);
                self.wake.notify();
                true
            }
            Ctrl::PtyClosed => {
                // 关键：EOF 之后 PTY 队列里可能还压着若干块数据，必须排空再收尾。
                while let Ok((bytes, chunk_pgid)) = self.pty_rx.try_recv() {
                    self.current_pgid = chunk_pgid;
                    self.feed(&bytes);
                }
                // PTY 已 EOF：录制不再可能有新字节，停止并保留 buffer 供导出。
                self.recorder.stop();
                // 不要立刻退出：子进程退出后 UI 仍可能拉取最后一帧并展示退出状态。
                self.pty_closed = true;
                self.events.send(CoreEvent::Exited);
                true
            }
            Ctrl::Shutdown => false,
        }
    }

    /// 把 `Term` 的 damage 转成 UI 可消费的帧。
    fn fill(&mut self, frame: &mut Frame) {
        use std::sync::atomic::Ordering::Relaxed;
        let start = Instant::now();
        fill_frame(
            &mut self.term,
            frame,
            &self.palette.read(),
            self.force_full,
            self.search_span,
            self.refresh_zerowidth,
        );
        self.force_full = false;
        self.refresh_zerowidth = false;
        self.fill_images(frame);
        let nanos = start.elapsed().as_nanos() as u64;
        self.stats.pulls.fetch_add(1, Relaxed);
        self.stats.fill_nanos.fetch_add(nanos, Relaxed);
        self.stats
            .cells_copied
            .fetch_add(frame.copied_cells as u64, Relaxed);
    }

    /// 按当前滚动位置把图片锚点展开成视口行，写进帧。
    ///
    /// 位置解析与生命周期淘汰都在 [`ImageStore::place`] 里按 `RowId` 完成：
    /// 行身份找不到就 drop，不再有 `scroll_total` 时间轴。
    fn fill_images(&mut self, frame: &mut Frame) {
        frame.images.clear();
        frame.image_placements.clear();
        let sixel = self.sixel_enabled.load(Ordering::Relaxed);
        let iip = self.iip_enabled.load(Ordering::Relaxed);
        if !sixel && !iip && self.kitty_store.is_empty() {
            return;
        }
        let grid = self.term.grid();
        let display_offset = grid.display_offset();
        let rows = self.term.screen_lines();
        let cols = self.term.columns();

        if sixel || iip {
            let start = frame.images.len();
            self.images.place(
                grid,
                display_offset,
                rows,
                cols,
                self.cell_height,
                &mut frame.images,
            );
            let cell_w = u32::from(self.cell_width.max(1));
            let cell_h = u32::from(self.cell_height.max(1));
            for image in &frame.images[start..] {
                let cells_w = image.width.div_ceil(cell_w).clamp(1, u32::from(u16::MAX)) as u16;
                let cells_h = image.height.div_ceil(cell_h).clamp(1, u32::from(u16::MAX)) as u16;
                frame.image_placements.push(ImagePlacementMeta {
                    placement_id: image.id,
                    image_id: image.id,
                    row_id: image.row_id,
                    source_rect: None,
                    cells_w,
                    cells_h,
                    z_index: -1,
                    above_text: false,
                });
            }
        }

        self.kitty_store.place_frame(
            grid,
            display_offset,
            rows,
            cols,
            &mut frame.images,
            &mut frame.image_placements,
        );
    }
}

/// 本批字节里是否有零宽码位（组合音标、ZWJ、变体选择符等）。
///
/// alacritty 的 `width() == 0` 分支只把字符挂到前一格，不产生 damage；调用方
/// 据此强制一次整帧刷新，避免后到的组合字符丢失。宽度判定用与 alacritty 相同
/// 的 unicode-width 表，避免两边对“零宽”的定义不一致。
pub(crate) fn has_zero_width_chars(bytes: &[u8]) -> bool {
    use unicode_width::UnicodeWidthChar;

    if bytes.is_ascii() {
        return false;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        // 只有合法前缀能解码；PTY 在 UTF-8 中间切块时尾部的半个字符交给下一批，
        // 这里不能因为“尾部不完整”就整帧刷新（否则大段中文输出每块都全刷）。
        Err(e) => match std::str::from_utf8(&bytes[..e.valid_up_to()]) {
            Ok(text) => text,
            Err(_) => return false,
        },
    };
    text.chars().any(|c| c.width() == Some(0))
}

/// 把 `Term` 的 damage 转成 UI 可消费的帧（actor 与 bench 共用）。
pub fn fill_frame<T: EventListener>(
    term: &mut Term<T>,
    frame: &mut Frame,
    palette: &Palette,
    force_full: bool,
    search: Option<Span>,
    refresh_zerowidth: bool,
) {
    let cols = term.columns();
    let rows = term.screen_lines();
    // 组合字符是极少数：没有零宽输入、且帧里本来就没有记录时，整屏拷贝保持
    // 无分支热路径（否则 200x50 整屏 pull 会慢一倍）。只有确实可能有组合字符时
    // 才多读每格的 `Cell::zerowidth()`。
    let had_zerowidth = frame.has_zerowidth();
    frame.ensure_size(cols, rows);

    frame.generation += 1;
    frame.skipped = false;
    frame.damage.clear();
    frame.full = false;

    // OSC 4/10/11/12 设置的颜色只存在 `Term::colors()`；Frame 的取色全部走
    // Palette。有覆盖时克隆一份调色板叠加，热路径（无覆盖）零额外分配。
    let effective_palette = {
        let colors = term.colors();
        let mut dirty = false;
        for i in 0..COLOR_COUNT {
            if colors[i].is_some() {
                dirty = true;
                break;
            }
        }
        if dirty {
            let mut p = palette.clone();
            for i in 0..COLOR_COUNT {
                if let Some(rgb) = colors[i] {
                    let packed =
                        (u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b);
                    p.set_rgb(i, packed);
                }
            }
            Some(p)
        } else {
            None
        }
    };
    let palette = effective_palette.as_ref().unwrap_or(palette);

    let display_offset = term.grid().display_offset();
    // 滚动历史可见时行号与视口不再一一对应；配色切换等场景要求强制整屏。
    let mut full = force_full || display_offset != 0;

    if !full {
        {
            match term.damage() {
                TermDamage::Full => full = true,
                TermDamage::Partial(iter) => {
                    for d in iter {
                        if d.line < rows {
                            let left = d.left.min(cols.saturating_sub(1));
                            let right = d.right.min(cols.saturating_sub(1));
                            if left <= right {
                                frame.damage.push(LineDamage {
                                    line: d.line as u16,
                                    left: left as u16,
                                    right: right as u16,
                                });
                            }
                        }
                    }
                }
            }
        }
        term.reset_damage();
    } else {
        let _ = term.damage();
        term.reset_damage();
    }

    frame.full = full;
    frame.display_offset = display_offset;
    frame.mode = term.mode().bits();
    frame.copied_cells = 0;

    {
        let grid = term.grid();
        if full {
            frame.damage.clear();
            frame.reset_links();
            frame.clear_zerowidth();
            // 视口行 -> grid 行：display_offset > 0 时顶部是 Line(-offset)
            let origin = -(display_offset as i32);
            let scan_zerowidth = refresh_zerowidth || had_zerowidth;
            if scan_zerowidth {
                for row in 0..rows {
                    let line = Line(row as i32 + origin);
                    let base = row * cols;
                    for col in 0..cols {
                        let cell = &grid[Point::new(line, Column(col))];
                        let data = CellData::from_cell(cell, palette);
                        let link = cell.hyperlink();
                        let zerowidth = cell.zerowidth().unwrap_or(&[]);
                        if zerowidth.is_empty() {
                            frame.put(base + col, data, link.as_ref().map(|h| h.uri()));
                        } else {
                            frame.put_zerowidth(
                                base + col,
                                data,
                                link.as_ref().map(|h| h.uri()),
                                zerowidth,
                            );
                        }
                    }
                }
            } else {
                // 热路径：与加入零宽支持前完全一致，避免为罕见组合字符拖慢整屏。
                for row in 0..rows {
                    let line = Line(row as i32 + origin);
                    let base = row * cols;
                    for col in 0..cols {
                        let cell = &grid[Point::new(line, Column(col))];
                        let link = cell.hyperlink();
                        frame.put(
                            base + col,
                            CellData::from_cell(cell, palette),
                            link.as_ref().map(|h| h.uri()),
                        );
                    }
                }
            }
            frame.copied_cells = (rows * cols) as u32;
        } else {
            // 一帧的 renderer 按整行绘制；Frame 也必须整行与 Term 一致。
            // 若只合并 damage 的 left..right，damage 之外仍是旧 cell，renderer
            // 绘制整行时就会把旧字符重新画出来（dsh 整屏重写时非常明显）。
            for i in 0..frame.damage.len() {
                let d = frame.damage[i];
                let line = Line(d.line as i32);
                let base = d.line as usize * cols;
                for col in 0..cols {
                    let cell = &grid[Point::new(line, Column(col))];
                    let data = CellData::from_cell(cell, palette);
                    let link = cell.hyperlink();
                    let zerowidth = cell.zerowidth().unwrap_or(&[]);
                    if zerowidth.is_empty() {
                        frame.put(base + col, data, link.as_ref().map(|h| h.uri()));
                    } else {
                        frame.put_zerowidth(
                            base + col,
                            data,
                            link.as_ref().map(|h| h.uri()),
                            zerowidth,
                        );
                    }
                }
                frame.copied_cells += cols as u32;
            }

            // damage 不是唯一真相：alacritty 的 TermDamage 仍可能漏标整行
            // （第三方 TUI 的 CUP 整行重写尤其常见）。以 Frame 作为上一帧，
            // 逐 cell 对账；漏标 cell 只补对应行并追加 damage。这样 renderer
            // 仍然走增量路径，不做整屏兜底。
            //
            // 对账不能只比 `CellData`：零宽组合字符挂在独立的 side table 上，
            // 滚动/重写后 base char 可能不变而组合字符已消失；超链接也只在
            // Frame 的 URI 表里。两者都必须参与比较，否则会留下幽灵重音或
            // 过期链接。
            let mut reconciled_rows = vec![false; rows];
            for row in 0..rows {
                let line = Line(row as i32);
                let base = row * cols;
                for col in 0..cols {
                    let cell = &grid[Point::new(line, Column(col))];
                    let data = CellData::from_cell(cell, palette);
                    let link = cell.hyperlink();
                    let expected_uri = link.as_ref().map(|h| h.uri());
                    let zerowidth = cell.zerowidth().unwrap_or(&[]);
                    let index = base + col;
                    let old = frame.cells.get(index).copied();
                    let old_uri = old.and_then(|old| match old.link as usize {
                        0 => None,
                        idx => frame.hyperlinks.get(idx).map(String::as_str),
                    });
                    let mut old_without_link = old.unwrap_or_default();
                    old_without_link.link = 0;
                    // 全表都没有组合字符时跳过逐格 HashMap 查找（常见路径）。
                    let zero_same = (zerowidth.is_empty() && !frame.has_zerowidth())
                        || frame.zerowidth_at(row, col) == zerowidth;
                    let same = old.is_some()
                        && old_without_link == data
                        && zero_same
                        && old_uri == expected_uri;
                    if !same {
                        // 即使本次没有零宽字符也必须走 `put_zerowidth`：`put`
                        // 不会删除该格上一帧残留的组合字符记录。
                        frame.put_zerowidth(index, data, expected_uri, zerowidth);
                        reconciled_rows[row] = true;
                    }
                }
            }
            for (row, changed) in reconciled_rows.into_iter().enumerate() {
                if changed && !frame.damage.iter().any(|d| d.line as usize == row) {
                    frame.damage.push(LineDamage {
                        line: row as u16,
                        left: 0,
                        right: cols.saturating_sub(1) as u16,
                    });
                }
            }
        }

        // 视口行身份：无论整屏还是脏行路径都全量刷新（rows 次 u64 写入），
        // 这样滚动/行移动后不会留下旧 RowId。图片 placement 只认这里。
        frame.row_ids.resize(rows, 0);
        let origin = -(display_offset as i32);
        for row in 0..rows {
            frame.row_ids[row] = grid.row_id(Line(row as i32 + origin));
        }
    }

    let offset = display_offset;
    frame.selection = selection_span(term, rows, cols, offset);
    frame.search = search;

    let cursor = term.grid().cursor.point;
    let cursor_row = cursor.line.0 + display_offset as i32;
    frame.cursor = CursorState {
        line: cursor_row.clamp(0, rows.saturating_sub(1) as i32) as u16,
        col: (cursor.column.0 as u16).min(cols.saturating_sub(1) as u16),
        shape: CursorShape::from_vte(term.cursor_style().shape),
        visible: term.mode().contains(TermMode::SHOW_CURSOR),
    };
}

#[cfg(test)]
mod tests {

    #[test]
    fn foreground_reset_respects_flags_owner() {
        // 回到 shell 总是复位（shell 不继承应用协议）。
        assert!(should_reset_foreground_keyboard(7, 7, 0, false));
        assert!(should_reset_foreground_keyboard(7, 7, 42, false));
        // 即使 owner 被采样成 shell（子进程缓冲输出），也按 shell 复位。
        assert!(should_reset_foreground_keyboard(7, 7, 7, false));
        // 声明 flags 的 owner 回到前台：保留。
        assert!(!should_reset_foreground_keyboard(42, 7, 42, true));
        // owner 已消失（不存在的 pgrp）：复位。
        assert!(should_reset_foreground_keyboard(43, 7, i32::MAX - 1, true));
        // owner 未知：沿用 prev_dead。
        assert!(should_reset_foreground_keyboard(43, 7, 0, true));
        assert!(!should_reset_foreground_keyboard(43, 7, 0, false));
    }
    #[test]
    fn pump_reader_forwards_bytes_then_reports_pty_closed() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let (mut writer, reader) = UnixStream::pair().unwrap();
        let (tx, rx) = crossbeam_channel::bounded::<(Vec<u8>, i32)>(8);
        let (ctrl_tx, ctrl_rx) = crossbeam_channel::bounded::<Ctrl>(8);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = std::thread::spawn(move || pump_reader(reader, tx, ctrl_tx, None, stop));

        writer.write_all(b"abc").unwrap();
        writer.write_all(b"defg").unwrap();
        // 两次 write 可能被合成一次 read（流式语义），按字节数收齐再断言。
        let mut got = Vec::new();
        while got.len() < 7 {
            let (chunk, _pgid) = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            got.extend_from_slice(&chunk);
        }
        assert_eq!(got, b"abcdefg");

        // 写端关闭 -> Ok(0) -> 退出并发 Ctrl::PtyClosed
        drop(writer);
        handle.join().unwrap();
        assert!(matches!(
            ctrl_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            Ctrl::PtyClosed
        ));
    }

    use super::*;

    fn test_image(w: u32, h: u32) -> SixelImage {
        SixelImage {
            width: w,
            height: h,
            rgba: vec![255; w as usize * h as usize * 4],
        }
    }

    /// 5 行视口的测试终端；scrollback 可配置。
    fn test_term(rows: usize, scrollback: usize) -> Term<alacritty_terminal::event::VoidListener> {
        use alacritty_terminal::event::VoidListener;
        let size = GridSize::new(80, rows);
        let config = TermConfig {
            scrolling_history: scrollback,
            ..TermConfig::default()
        };
        Term::new(config, &size, VoidListener)
    }

    /// 输出若干行，制造可回滚历史（视口 5 行时第 5 个 LF 起开始滚动）。
    fn feed_lines(term: &mut Term<alacritty_terminal::event::VoidListener>, count: usize) {
        let mut processor: Processor = Processor::new();
        for i in 0..count {
            processor.advance(term, format!("L{i}\r\n").as_bytes());
        }
    }

    #[test]
    fn undamaged_side_write_is_reconciled_into_frame() {
        let mut term = test_term(2, 0);
        let mut processor: Processor = Processor::new();
        let mut frame = Box::new(Frame::default());
        let palette = Palette::default();
        processor.advance(&mut term, b"ABCDE");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        // 模拟某条 damage 漏标的整行旁路写：直接改 grid，不经过 Processor。
        {
            let grid = term.grid_mut();
            for (i, ch) in "xy   ".chars().enumerate() {
                grid[Point::new(Line(0), Column(i))].c = ch;
            }
        }
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        assert_eq!(
            frame.cell(0, 0).ch,
            'x' as u32,
            "漏标行必须通过对账补进 Frame"
        );
        assert_eq!(frame.cell(0, 1).ch, 'y' as u32, "漏标行第二格也必须补");
        assert!(
            frame.damage.iter().any(|d| d.line == 0),
            "补行必须带 damage"
        );
    }

    #[test]
    fn printable_writes_damage_every_written_cell() {
        use alacritty_terminal::term::TermDamage;
        let mut term = test_term(2, 0);
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, b"ABCDE");
        term.reset_damage();
        processor.advance(&mut term, b"\x1b[1;1Hxy");
        let mut bounds = None;
        match term.damage() {
            TermDamage::Full => panic!("expected partial damage"),
            TermDamage::Partial(iter) => {
                for d in iter {
                    if d.line == 0 {
                        bounds = Some((d.left, d.right));
                    }
                }
            }
        }
        let (left, right) = bounds.expect("line 0 must be damaged");
        assert!(
            left <= 0 && right >= 1,
            "writes at cols 0..=1 must expand damage: {left}..={right}"
        );
    }

    #[test]
    fn damaged_line_refreshes_the_whole_frame_row() {
        let mut term = test_term(2, 0);
        let mut processor: Processor = Processor::new();
        let mut frame = Box::new(Frame::default());
        let palette = Palette::default();
        processor.advance(&mut term, b"ABCDE");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        // 人为把 damage 范围之外的 cell 弄脏，模拟旧 Frame 残留。
        frame.cells[10].ch = 'Z' as u32;
        processor.advance(&mut term, b"\x1b[1;1Hxy");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        assert!(!frame.full, "本用例需要 partial damage 才有区分度");
        assert_ne!(frame.cell(0, 10).ch, 'Z' as u32, "damage 行必须整行刷新");
    }

    /// 组合字符跨 chunk 到达时不会被 `has_zero_width_chars` 识别（半个 UTF-8），
    /// Frame 可能先看到 base char；后续整行重写必须同时清掉旧组合字符，否则
    /// `e` + `◌́` 会变成 `x` + `◌́` 的幽灵重音。
    #[test]
    fn stale_combining_mark_is_dropped_when_cell_is_rewritten() {
        let mut term = test_term(4, 0);
        let mut processor: Processor = Processor::new();
        let mut frame = Box::new(Frame::default());
        let palette = Palette::default();
        processor.advance(&mut term, b"a");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        // UTF-8 组合音标被 PTY/测试 chunk 边界切开：两个 chunk 单独都判定不了
        // 零宽字符，不会触发整帧刷新。
        processor.advance(&mut term, b"\xcc");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        processor.advance(&mut term, b"\x81");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        processor.advance(&mut term, b"b\x1b[1;1Hx");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        assert_eq!(frame.cell(0, 0).ch, 'x' as u32);
        assert!(
            frame.zerowidth_at(0, 0).is_empty(),
            "重写后不能残留上一帧的组合字符: {:?}",
            frame.zerowidth_at(0, 0)
        );
        assert!(
            frame.damage.iter().any(|d| d.line == 0),
            "重写行必须标 damage"
        );
    }

    /// 直接在 Frame 上模拟“上一帧有组合字符、本帧网格里没有”的旁路变化，
    /// 对账必须发现并删除 side table 记录（不能只比 `CellData`）。
    #[test]
    fn reconcile_clears_frame_combining_mark_absent_from_grid() {
        let mut term = test_term(2, 0);
        let mut processor: Processor = Processor::new();
        let mut frame = Box::new(Frame::default());
        let palette = Palette::default();
        processor.advance(&mut term, b"e");
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        // 旧帧残留：cell 内容与 Term 完全一致，只多了一个组合字符。
        frame.put_zerowidth(0, *frame.cell(0, 0), None, &['\u{301}']);
        term.reset_damage();
        fill_frame(&mut term, &mut frame, &palette, false, None, false);
        assert!(
            frame.zerowidth_at(0, 0).is_empty(),
            "对账必须清掉 Term 里不存在的组合字符"
        );
        assert!(
            frame.damage.iter().any(|d| d.line == 0),
            "补写行必须标 damage"
        );
    }

    #[test]
    fn image_clear_scanner_does_not_replay_matched_tail() {
        let mut scanner = ImageClearScanner::default();
        assert!(!scanner.feed(b"\x1b["));
        assert!(scanner.feed(b"2J"), "跨 chunk 的 2J 必须命中一次");
        assert!(
            !scanner.feed(b"plain text"),
            "已处理的 2J 不能在下一块再次命中"
        );
        assert!(scanner.feed(b"\x1b[3J"), "新的 3J 仍必须命中");

        // ECH 也只在结束于新字节时记录，避免 tail 重复擦除。
        let mut scanner = ImageClearScanner::default();
        assert!(!scanner.feed(b"\x1b[3"));
        assert!(!scanner.feed(b"X"));
        assert_eq!(scanner.ech, vec![Some(3)]);
    }

    #[test]
    fn image_clear_boundary_scanner_splits_once_per_sequence() {
        let mut scanner = ImageClearBoundaryScanner::default();
        assert!(scanner.feed(b"\x1b[").is_empty());
        assert_eq!(
            scanner.feed(b"2Jafter"),
            vec![2],
            "跨 chunk 的 2J 只在结束处切一次"
        );
        assert!(
            scanner.feed(b"plain text").is_empty(),
            "已处理的 2J 不能在下一块再次切分"
        );
        assert_eq!(scanner.feed(b"\x1b[3J").len(), 1);
        assert_eq!(
            scanner.feed(b"\x1b[2Jx\x1b[?1049h").len(),
            2,
            "同块两个 clear 各自产生切点"
        );
    }

    #[test]
    fn color_query_scanner_finds_palette_sequences() {
        let mut scanner = ColorQueryScanner::default();
        // query 跨 chunk：结束位置相对第二个 chunk 的字节偏移。
        assert!(scanner.feed(b"\x1b]4;1;?").is_empty());
        assert_eq!(scanner.feed(b"\x07rest"), vec![1]);
        // BEL 与 ST 终止都识别。
        assert_eq!(scanner.feed(b"\x1b]10;?\x1b\\\x1b]11;?\x07"), vec![8, 15]);
        // OSC 104/110 复位、OSC 52 不是调色板查询，不切分。
        assert!(scanner
            .feed(b"\x1b]104;1\x07\x1b]110\x07\x1b]52;c;SGVsbG8=\x07")
            .is_empty());
        // 同一块先 set 再 query：两个序列结束点都应切出，段后 flush 才能
        // 让 query 看到 set 后的颜色。
        assert_eq!(
            scanner.feed(b"\x1b]4;1;rgb:ff/00/00\x07\x1b]4;1;?\x07"),
            vec![19, 27]
        );
    }

    #[test]
    fn image_placement_follows_row_id_across_scroll() {
        let mut term = test_term(5, 10);
        feed_lines(&mut term, 10);
        assert!(term.grid().history_size() >= 2, "需要可回滚历史");

        let line = Line(2);
        let row_id = term.grid().row_id(line);
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(line, Column(2)),
            row_id,
            0,
            true,
            80,
        );

        let mut out = Vec::new();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].row, out[0].col), (2, 2));
        assert_eq!(out[0].row_id, row_id);

        // 视口上滚 2 行：同一逻辑行在屏幕上下移 2 行，RowId 不变。
        term.scroll_display(Scroll::Delta(2));
        let offset = term.grid().display_offset();
        out.clear();
        store.place(term.grid(), offset, 5, 80, 16, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].row, 4, "视口行必须随 display_offset 移动");
        assert_eq!(out[0].row_id, row_id, "滚动只改变视口投影，不改变 RowId");
    }

    #[test]
    fn image_is_dropped_when_row_id_is_reset() {
        let mut term = test_term(5, 10);
        let row_id = term.grid().row_id(Line(1));
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Iip,
            test_image(16, 16),
            Point::new(Line(1), Column(0)),
            row_id,
            0,
            true,
            80,
        );

        // CSI 1J：光标移到第 5 行后清上方，被清的 Row 会拿到全新 RowId。
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, b"\x1b[5;1H\x1b[1J");
        assert_eq!(
            term.grid().find_row_id(row_id),
            None,
            "reset 后旧 RowId 必须消失"
        );

        let mut out = Vec::new();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert!(out.is_empty());
        assert!(
            store.images.is_empty(),
            "RowId 消失的 placement 必须显式 drop"
        );
        assert_eq!(store.bytes, 0);
    }

    #[test]
    fn image_above_viewport_is_kept_until_row_is_evicted() {
        let mut term = test_term(5, 3);
        feed_lines(&mut term, 8);
        assert_eq!(term.grid().history_size(), 3, "history 应到上限");

        let oldest = term.grid().topmost_line();
        let row_id = term.grid().row_id(oldest);
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Iip,
            test_image(16, 16),
            Point::new(oldest, Column(0)),
            row_id,
            0,
            true,
            80,
        );

        // 完全在视口上方但仍在 scrollback 里：保留以便滚回，不输出 placement。
        let mut out = Vec::new();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert!(out.is_empty());
        assert_eq!(store.images.len(), 1, "仍可达的历史行不能提前释放");

        // 继续输出把最旧行挤出 scrollback：RowId 消失后必须显式释放。
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, b"more\r\nmore\r\nmore\r\n");
        assert_eq!(term.grid().find_row_id(row_id), None, "最旧行必须被淘汰");
        out.clear();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert!(out.is_empty());
        assert!(store.images.is_empty(), "RowId 淘汰后 placement 必须释放");
        assert_eq!(store.bytes, 0);
    }

    #[test]
    fn fixed_image_keeps_screen_row_but_is_owned_by_row_id() {
        let mut term = test_term(5, 10);
        feed_lines(&mut term, 10);
        let line = Line(2);
        let row_id = term.grid().row_id(line);
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(line, Column(2)),
            row_id,
            0,
            false,
            80,
        );

        let mut out = Vec::new();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert_eq!(out[0].row, 2);

        // sixel_scrolling=false：屏幕行固定，不随视口滚动下移。
        term.scroll_display(Scroll::Delta(2));
        out.clear();
        store.place(term.grid(), 2, 5, 80, 16, &mut out);
        assert_eq!(out[0].row, 2, "固定图片锚定屏幕行");
        assert_eq!(out[0].row_id, row_id);

        // 逻辑行被 reset 后，固定图片也不能继续泄漏。
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, b"\x1b[5;1H\x1b[1J");
        assert_eq!(term.grid().find_row_id(row_id), None);
        out.clear();
        store.place(term.grid(), 2, 5, 80, 16, &mut out);
        assert!(out.is_empty());
        assert!(store.images.is_empty(), "固定图片的 RowId 消失后必须 drop");
    }

    #[test]
    fn toggling_scrolling_reanchors_with_row_id() {
        let mut term = test_term(5, 10);
        feed_lines(&mut term, 10);
        let line = Line(2);
        let row_id = term.grid().row_id(line);
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(line, Column(2)),
            row_id,
            0,
            true,
            80,
        );

        let mut out = Vec::new();
        term.scroll_display(Scroll::Delta(2));
        store.place(term.grid(), 2, 5, 80, 16, &mut out);
        assert_eq!(out[0].row, 4);

        // 切到固定模式：记录当前视口行，之后滚动不再移动。
        store.set_scrolling(false, term.grid(), 2);
        out.clear();
        store.place(term.grid(), 2, 5, 80, 16, &mut out);
        assert_eq!(out[0].row, 4);

        // 切回滚动模式：RowId 本身没变，按当前 offset 重新解析即可。
        store.set_scrolling(true, term.grid(), 2);
        out.clear();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert_eq!(out[0].row, 2, "回到底部后图片回到逻辑行");
        assert_eq!(out[0].row_id, row_id);
    }

    #[test]
    fn image_store_clear_kind_keeps_other_protocol() {
        let term = test_term(5, 10);
        let row_id = term.grid().row_id(Line(0));
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(0), Column(0)),
            row_id,
            0,
            true,
            80,
        );
        store.push_rgba(
            ImageKind::Iip,
            8,
            8,
            vec![7; 8 * 8 * 4],
            Point::new(Line(1), Column(1)),
            term.grid().row_id(Line(1)),
            0,
            true,
            80,
        );
        assert_eq!(store.images.len(), 2);
        assert!(store.bytes > 0);
        store.clear_kind(ImageKind::Iip);
        assert_eq!(store.images.len(), 1);
        assert_eq!(store.images[0].kind, ImageKind::Sixel);
        let mut out = Vec::new();
        store.place(term.grid(), 0, 5, 80, 16, &mut out);
        assert_eq!(out.len(), 1, "清除 IIP 不应带走 Sixel");
        store.clear_kind(ImageKind::Sixel);
        assert!(store.images.is_empty());
        assert_eq!(store.bytes, 0);
    }

    #[test]
    fn image_store_clears_and_drops_empty() {
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(0), Column(0)),
            0,
            0,
            true,
            80,
        );
        store.push(
            ImageKind::Sixel,
            test_image(0, 16),
            Point::new(Line(0), Column(0)),
            0,
            0,
            true,
            80,
        );
        assert_eq!(store.images.len(), 1);
        assert!(store.bytes > 0);
        store.clear();
        assert!(store.images.is_empty());
        assert_eq!(store.bytes, 0);
    }

    #[test]
    fn image_ids_are_generation_safe_after_clear() {
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(0), Column(0)),
            0,
            0,
            true,
            80,
        );
        let old = (store.images[0].id, store.images[0].source_id);
        store.clear();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(0), Column(0)),
            0,
            0,
            true,
            80,
        );
        let new = (store.images[0].id, store.images[0].source_id);
        assert!(new.0 > old.0, "placement ID 在 clear 后仍必须单调");
        assert!(new.1 > old.1, "source ID 在 clear 后仍必须单调");
    }

    #[test]
    fn ech_erase_range_starts_at_cursor_and_clamps() {
        // CSI X：缺省 1 格，从光标列开始（不是光标左侧）。
        assert_eq!(ech_erase_range(4, None, 10), (4, 5));
        assert_eq!(ech_erase_range(4, Some(3), 10), (4, 7));
        // 0 也按 1 格；超出屏宽夹到 cols。
        assert_eq!(ech_erase_range(0, Some(0), 10), (0, 1));
        assert_eq!(ech_erase_range(8, Some(9), 10), (8, 10));
        // 光标在最后一行末尾/列数之外不能越界。
        assert_eq!(ech_erase_range(10, Some(2), 10), (10, 10));
        assert_eq!(ech_erase_range(usize::MAX, Some(1), 10), (10, 10));
    }

    #[test]
    fn ech_rectangle_removes_only_intersecting_image() {
        let term = test_term(5, 10);
        let row_id = term.grid().row_id(Line(2));
        let mut store = ImageStore::default();
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(2), Column(0)),
            row_id,
            0,
            true,
            80,
        );
        store.push(
            ImageKind::Sixel,
            test_image(16, 16),
            Point::new(Line(2), Column(8)),
            row_id,
            0,
            true,
            80,
        );
        store.erase_viewport_rectangle(term.grid(), 2, 1, 3, 0, 80, 5, 8, 16);
        assert_eq!(store.images.len(), 1);
        assert_eq!(store.images[0].col, 8);
    }

    #[test]
    fn scroll_position_pack_roundtrip() {
        for &(offset, history) in &[(0usize, 0usize), (3, 100), (100, 100), (0, 12345)] {
            let (o, h) = unpack_scroll(pack_scroll(offset, history));
            assert_eq!((o, h), (offset, history));
        }
        // 超大值饱和而不是回绕（实际 scrollback 远小于 u32::MAX）
        let bits = pack_scroll(u32::MAX as usize + 9, u32::MAX as usize + 7);
        assert_eq!(unpack_scroll(bits), (u32::MAX as usize, u32::MAX as usize));
    }

    #[test]
    fn scroll_position_requires_history() {
        let none = ScrollPosition {
            offset: 0,
            history: 0,
            rows: 24,
        };
        assert!(!none.scrollable());
        assert_eq!(none.thumb(0.1), None);
        assert_eq!(none.total(), 24);
        assert_eq!(none.offset_for_track_fraction(0.5, 0.1), 0);

        let empty_view = ScrollPosition {
            offset: 0,
            history: 100,
            rows: 0,
        };
        assert!(!empty_view.scrollable());
        assert_eq!(empty_view.thumb(0.1), None);
    }

    #[test]
    fn scroll_thumb_geometry_endpoints_and_min_size() {
        let pos = ScrollPosition {
            offset: 0,
            history: 100,
            rows: 20,
        };
        let (top_bottom, h) = pos.thumb(0.0).expect("scrollable");
        // 视口占 20/120，thumb 高 1/6；在底部时 thumb 顶 = 1 - h。
        assert!((h - 20.0 / 120.0).abs() < 1e-6, "thumb height={h}");
        assert!(
            (top_bottom - (1.0 - h)).abs() < 1e-6,
            "bottom top={top_bottom}"
        );

        let (top_top, _) = ScrollPosition { offset: 100, ..pos }.thumb(0.0).unwrap();
        assert!(top_top.abs() < 1e-6, "顶部 thumb 顶必须为 0: {top_top}");

        // 长历史下 thumb 被最小高度托底。
        let long = ScrollPosition {
            offset: 0,
            history: 100_000,
            rows: 20,
        };
        let (_, min_h) = long.thumb(0.08).unwrap();
        assert!((min_h - 0.08).abs() < 1e-6, "min thumb={min_h}");
        let (_, tiny) = long.thumb(0.0).unwrap();
        assert!(tiny < 0.001, "没有 min 时应非常小: {tiny}");
    }

    #[test]
    fn scroll_track_fraction_maps_to_top_and_bottom() {
        let pos = ScrollPosition {
            offset: 10,
            history: 100,
            rows: 20,
        };
        let min = 0.08;
        assert_eq!(
            pos.offset_for_track_fraction(0.0, min),
            100,
            "点顶部 = 最旧"
        );
        assert_eq!(pos.offset_for_track_fraction(1.0, min), 0, "点底部 = 最新");
        assert_eq!(pos.offset_for_track_fraction(-5.0, min), 100, "越界夹取");
        assert_eq!(pos.offset_for_track_fraction(5.0, min), 0, "越界夹取");

        // thumb 顶 ↔ offset 往返：thumb(top) 后反推应回到原 offset。
        let (top, _) = pos.thumb(min).unwrap();
        assert_eq!(
            pos.offset_for_thumb_top(top, min),
            10,
            "thumb 顶 ↔ offset 往返"
        );
    }

    #[test]
    fn scroll_thumb_offset_roundtrip_is_monotonic() {
        let pos = ScrollPosition {
            offset: 0,
            history: 500,
            rows: 30,
        };
        let min = 0.05;
        let mut last = usize::MAX;
        for i in 0..=20 {
            let top = i as f32 / 20.0;
            let offset = pos.offset_for_thumb_top(top, min);
            assert!(
                offset <= last,
                "top 增大时 offset 必须单调下降: {offset} > {last}"
            );
            last = offset;
        }
        assert_eq!(pos.offset_for_thumb_top(0.0, min), 500);
        assert_eq!(pos.offset_for_thumb_top(1.0, min), 0);
    }

    #[test]
    fn write_queue_is_fifo_bounded_and_close_wakes_consumer() {
        let queue = WriteQueue::new();
        assert!(queue.push(b"first".to_vec()).is_ok());
        assert!(queue.push(b"second".to_vec()).is_ok());
        assert_eq!(queue.pop().as_deref(), Some(&b"first"[..]));
        assert_eq!(queue.pop().as_deref(), Some(&b"second"[..]));

        // 字节上限：塞满 16 MiB 后下一条必须明确 Full，而不是无限增长/阻塞。
        assert!(queue.push(vec![1u8; WRITE_BACKLOG_BYTES]).is_ok());
        assert!(matches!(queue.push(vec![2u8]), Err(PushError::Full)));
        // 关闭后消费者立即被唤醒；生产者得到 Closed（静默，不刷丢弃日志）。
        queue.close();
        assert!(queue.pop().is_none());
        assert!(matches!(queue.push(vec![3u8]), Err(PushError::Closed)));
    }

    #[test]
    fn write_queue_chunk_cap_protects_against_tiny_message_flood() {
        let queue = WriteQueue::new();
        for _ in 0..WRITE_BACKLOG_CHUNKS {
            assert!(queue.push(vec![1u8]).is_ok());
        }
        assert!(matches!(queue.push(vec![2u8]), Err(PushError::Full)));
        queue.close();
    }

    #[test]
    fn mouse_press_and_release_are_all_or_nothing_at_capacity() {
        let press = b"\x1b[<0;10;5M".to_vec();
        let release = b"\x1b[<0;10;5m".to_vec();
        assert!(
            release.len() <= MOUSE_RELEASE_RESERVE_BYTES,
            "release 编码 {} B 超过预留 {MOUSE_RELEASE_RESERVE_BYTES} B",
            release.len()
        );

        // (a) 正好放得下 press + release 预留：两者都必须成功，而且中间的
        // 普通输入不能偷走 release 的预留空间。
        let queue = WriteQueue::new();
        let fill = WRITE_BACKLOG_BYTES - MOUSE_RELEASE_RESERVE_BYTES - press.len();
        assert!(queue.push(vec![1u8; fill]).is_ok());
        assert!(queue.push_mouse_press(press.clone()).is_ok());
        assert!(matches!(queue.push(vec![2u8]), Err(PushError::Full)));
        assert!(queue.push_mouse_release(release.clone(), true).is_ok());
        assert_eq!(queue.pop().unwrap().len(), fill);
        assert_eq!(queue.pop().unwrap(), press);
        assert_eq!(queue.pop().unwrap(), release);
        queue.close();
        assert!(queue.pop().is_none());

        // (b) 连 press 都放不下：press/release 必须同时失败，不能只进 release。
        let queue = WriteQueue::new();
        assert!(queue.push(vec![3u8; WRITE_BACKLOG_BYTES]).is_ok());
        assert!(matches!(
            queue.push_mouse_press(press.clone()),
            Err(PushError::Full)
        ));
        assert!(matches!(
            queue.push_mouse_release(release.clone(), true),
            Err(PushError::Full)
        ));
        assert!(matches!(
            queue.push_mouse_release(release.clone(), false),
            Err(PushError::Full)
        ));
        assert_eq!(queue.pop().unwrap().len(), WRITE_BACKLOG_BYTES);
        queue.close();
        assert!(queue.pop().is_none(), "press 失败后不允许出现孤立 release");
    }

    #[test]
    fn mouse_release_without_enqueued_press_is_dropped_even_after_drain() {
        let press = b"\x1b[<0;10;5M".to_vec();
        let release = b"\x1b[<0;10;5m".to_vec();

        let queue = WriteQueue::new();
        assert!(queue.push(vec![4u8; WRITE_BACKLOG_BYTES]).is_ok());
        assert!(matches!(
            queue.push_mouse_press(press),
            Err(PushError::Full)
        ));
        // writer 随后把整块字节写完、腾出了空间；press 已被拒，release
        // 仍不能单独进队列，否则应用会收到没有按下的抬起事件。
        assert_eq!(queue.pop().unwrap().len(), WRITE_BACKLOG_BYTES);
        assert!(matches!(
            queue.push_mouse_release(release.clone(), true),
            Err(PushError::Full)
        ));
        assert!(matches!(
            queue.push_mouse_release(release, false),
            Err(PushError::Full)
        ));
        queue.close();
        assert!(queue.pop().is_none(), "press 被拒后不允许出现孤立 release");
    }

    #[test]
    fn mouse_drag_full_queue_does_not_leave_orphan_release() {
        let press = b"\x1b[<0;3;3M".to_vec();
        let motion = b"\x1b[<32;4;4M".to_vec();
        let release = b"\x1b[<0;4;4m".to_vec();

        let queue = WriteQueue::new();
        let fill = WRITE_BACKLOG_BYTES - MOUSE_RELEASE_RESERVE_BYTES - press.len();
        assert!(queue.push(vec![7u8; fill]).is_ok());
        assert!(queue.push_mouse_press(press.clone()).is_ok());
        // 满队列时拖拽 motion 可以丢（下一次 motion 会带最新位置）；
        // release 必须占用 press 预留的槽位，否则 TUI 会卡在拖拽态。
        assert!(matches!(queue.push(motion), Err(PushError::Full)));
        assert!(queue.push_mouse_release(release.clone(), true).is_ok());

        assert_eq!(queue.pop().unwrap().len(), fill);
        assert_eq!(queue.pop().unwrap(), press);
        assert_eq!(queue.pop().unwrap(), release);
        queue.close();
        assert!(queue.pop().is_none(), "release 之后不允许再有孤立鼠标块");
    }

    #[test]
    fn mouse_release_reservation_covers_every_protocol_encoding() {
        use crate::mouse::{Modifiers, MouseButton};
        use alacritty_terminal::term::TermMode;
        let modes = [
            TermMode::MOUSE_REPORT_CLICK,
            TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE,
            TermMode::MOUSE_REPORT_CLICK | TermMode::UTF8_MOUSE,
            TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE,
        ];
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let ev = MouseEvent {
                button,
                action: MouseAction::Release,
                line: u16::MAX,
                col: u16::MAX,
                modifiers: Modifiers {
                    shift: true,
                    alt: true,
                    ctrl: true,
                },
            };
            for mode in modes {
                let encoded = mouse::encode(ev, mode).expect("release 必须能编码");
                assert!(
                    encoded.len() <= MOUSE_RELEASE_RESERVE_BYTES,
                    "{button:?} {mode:?} 的 release 编码 {} B 超过预留 {MOUSE_RELEASE_RESERVE_BYTES} B",
                    encoded.len()
                );
            }
        }
    }

    #[test]
    fn dropping_pane_handle_stops_blocked_plugin_read_within_1s() {
        use crate::transport::{
            PaneTransport, TransportControl, TransportHalves, TransportShutdown,
        };
        use std::os::unix::net::UnixStream;

        struct BlockingReader {
            stream: UnixStream,
            entered: Arc<AtomicBool>,
            exited: Arc<AtomicBool>,
        }

        impl Read for BlockingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.entered.store(true, Ordering::SeqCst);
                let n = self.stream.read(buf)?;
                self.exited.store(true, Ordering::SeqCst);
                Ok(n)
            }
        }

        struct NoopControl;
        impl TransportControl for NoopControl {
            fn resize(&mut self, _cols: u16, _rows: u16) {}
            fn close(&mut self) {}
        }

        struct BlockingTransport {
            reader: Option<BlockingReader>,
            writer: Option<UnixStream>,
            shutdown_stream: UnixStream,
        }

        impl PaneTransport for BlockingTransport {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                unreachable!("pane 只用 into_halves 后的 reader")
            }
            fn write_all(&mut self, _data: &[u8]) -> std::io::Result<()> {
                unreachable!("pane 只用 into_halves 后的 writer")
            }
            fn resize(&mut self, _cols: u16, _rows: u16) {}
            fn close(&mut self) {}
            fn into_halves(mut self: Box<Self>) -> std::io::Result<TransportHalves> {
                let reader = self.reader.take().expect("reader");
                let writer = self.writer.take().expect("writer");
                let shutdown_stream = self.shutdown_stream.try_clone()?;
                Ok(TransportHalves {
                    reader: Box::new(reader),
                    writer: Box::new(writer),
                    // 故意让 control.close 成为空操作：只有 PaneHandle::drop
                    // 直接调用 shutdown 才能唤醒读线程，验证生产接线。
                    control: Box::new(NoopControl),
                    shutdown: TransportShutdown::new(move || {
                        let _ = shutdown_stream.shutdown(std::net::Shutdown::Both);
                    }),
                })
            }
        }

        let (ours, theirs) = UnixStream::pair().unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let transport = BlockingTransport {
            reader: Some(BlockingReader {
                stream: ours.try_clone().unwrap(),
                entered: entered.clone(),
                exited: exited.clone(),
            }),
            writer: Some(ours.try_clone().unwrap()),
            shutdown_stream: ours,
        };
        let handle =
            spawn_with_transport(PaneConfig::default(), Backend::Plugin(Box::new(transport)))
                .expect("spawn plugin pane");

        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "reader 未在 2s 内进入阻塞 read");
            thread::sleep(Duration::from_millis(5));
        }

        drop(handle);

        let deadline = Instant::now() + Duration::from_secs(1);
        while !exited.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "PaneHandle drop 后 1s 内阻塞 reader 仍未退出"
            );
            thread::sleep(Duration::from_millis(5));
        }
        drop(theirs);
    }
    #[test]
    fn kitty_zero_id_placements_dedup_and_cap() {
        let mut store = KittyStore::default();
        store.resources.insert(
            1,
            KittyResource {
                source_id: 7,
                width: 10,
                height: 10,
                data: Arc::from(vec![0u8; 400]),
                bytes: 400,
            },
        );
        let cmd = PlacementCommand {
            image_id: 1,
            placement_id: 0,
            source_rect: None,
            columns: 0,
            rows: 0,
            z_index: 0,
            cursor_movement: CursorMovement::NoMove,
            composite: CompositePolicy::BelowText,
            quiet: 0,
        };
        for _ in 0..(MAX_KITTY_PLACEMENTS + 100) {
            store.place(cmd.clone(), Point::new(Line(0), Column(0)), 1, 80, 8, 16);
        }
        // 同图/同位置/同 z 的 p=0 只保留一份，根本到不了上限。
        assert_eq!(store.placements.len(), 1);
        // 换不同 row_id 才增长；超过上限后必须淘汰最老项。
        for row in 0..(MAX_KITTY_PLACEMENTS + 50) {
            store.place(
                cmd.clone(),
                Point::new(Line(0), Column(0)),
                row as u64 + 2,
                80,
                8,
                16,
            );
        }
        assert_eq!(store.placements.len(), MAX_KITTY_PLACEMENTS);
    }
}
