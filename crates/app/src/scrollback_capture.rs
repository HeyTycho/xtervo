// SPDX-License-Identifier: GPL-3.0-only
//! Manual Restart Session / clean-exit scrollback capture.
//!
//! 手动重启原先在 UI 线程逐个 pane 同步等 actor 回复（2s 超时/个）再同步
//! gzip；25 个卡住的 actor 可冻结窗口约 50 秒。这里把导出做成：
//! - 布局/cwd/Profile 与可跨线程的 [`ScrollbackExportHandle`] 在 UI 线程快速
//!   收集（不碰 actor）；
//! - 每个 leaf 的导出在后台线程执行，整批共享一个有界等待时间；每个 pane
//!   只拿一段有界切片（最后一个 pane 可用剩余预算），卡住的 pane 不会吃掉
//!   整批时间导致后续健康 pane 在发请求前就被跳过；
//! - 捕获按会话 cell 预算逐个进行：发送请求前按剩余 leaf 均分剩余预算，
//!   预留一份有界额度作为 `max_cells` 交给 actor/core，由 actor 按当前实际
//!   网格尺寸再次裁剪（pane 在计划后变宽也不会超预算）；成功编码只按实际
//!   消耗扣账并退回未用部分，超时/错误则保守保留预留（旧 actor 可能仍在
//!   按该额度分配快照），因此在途/迟到未编码快照与已编码 cell 合计不超过
//!   会话预算；
//! - `ScrollbackBlob::encode`（JSON + gzip + base64）与共享 session 预算在
//!   后台线程执行（clean exit 则在退出线程执行），不占 UI 线程。
//!
//! clean-exit 仍走同一套捕获/编码流程，保证 opt-in 开启时正常退出写出的
//! scrollback 与之前语义一致。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use xtervo_core::{ScrollbackExportHandle, ScrollbackSnapshot, SnapshotError};

use crate::session::{
    ScrollbackBlob, ScrollbackEncodeBudget, SnapshotV2, MAX_SCROLLBACK_CELLS_PER_SESSION,
};

/// 一次会话捕获允许等待所有 scrollback 导出的总墙钟上限。
///
/// 每个 pane 的 actor 回复自身超时仍是 2s；这里整批共享等待预算，超时的
/// leaf 只丢自己的历史，布局继续；手动重启时这段等待在后台线程。
pub const EXPORT_WAIT_BUDGET: Duration = Duration::from_secs(2);

/// 单个非末尾 leaf 在一次捕获中最多占用的等待切片。
///
/// 整批仍受 `timeout` 上限约束；除按剩余 leaf 数均分的份额外再设这个上限，
/// 让排在前面的慢 pane 只消耗有限时间，后续健康 pane 仍能拿到请求窗口。
pub const EXPORT_PER_PANE_SLICE: Duration = Duration::from_millis(500);

/// 调度器等导出 worker 返回超时错误的短宽限（不超过单 pane 切片的 1/4）。
///
/// 生产导出句柄在 `pane_wait` 后主动放弃 actor 回复并退出，调度器多等这一
/// 小段就能拿到超时结果并及时进入下一个 pane；旧 actor 仍可能按已预留的
/// `max_cells` 继续捕获，因此该请求的预算预留不会回收，后续 pane 只能使用
/// 扣除预留后的余额，合计不会超过会话 cell 预算。
const EXPORT_REPLY_GRACE: Duration = Duration::from_millis(10);

/// 单个 leaf 的可跨线程导出句柄（带 PaneId/当前网格尺寸用于日志与预算规划）。
#[derive(Clone)]
pub struct LeafExportHandle {
    pub pane_id: u64,
    pub handle: ScrollbackExportHandle,
    /// 捕获计划收集时该 pane 的字符网格（列/行），用于在请求历史前估算
    /// 可见屏占用，避免一次导出分配的未编码快照超出会话 cell 预算。
    pub cols: usize,
    pub rows: usize,
}

/// 一个窗口的 leaf 导出句柄，顺序与 `WindowSnapshot.tabs[*].tree` 的叶子
/// 前序一一对应。
#[derive(Clone)]
pub struct WindowExportHandles {
    pub window_id: u64,
    pub tabs: Vec<Vec<Option<LeafExportHandle>>>,
}

/// 一次 scrollback 捕获统计（日志/测试用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub exported: usize,
    pub dropped: usize,
    pub timed_out: usize,
}

/// 在多个独立线程里执行 jobs，整批最多等待 `timeout`。
///
/// 返回与输入同序的结果槽：超时/线程启动失败/panic 仍未完成的槽为 `None`。
/// 超时后不等待迟到线程（它们自身有界，结果发送失败会被忽略）。
pub fn run_bounded_exports<T: Send + 'static>(
    jobs: Vec<Box<dyn FnOnce() -> T + Send + 'static>>,
    timeout: Duration,
) -> Vec<Option<T>> {
    let total = jobs.len();
    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();
    if total == 0 {
        return results;
    }
    let (tx, rx) = mpsc::channel::<(usize, T)>();
    let mut pending = 0usize;
    for (index, job) in jobs.into_iter().enumerate() {
        let tx = tx.clone();
        match std::thread::Builder::new()
            .name(format!("scrollback-export-{index}"))
            .spawn(move || {
                let value = job();
                let _ = tx.send((index, value));
            }) {
            Ok(_join) => pending += 1,
            Err(error) => {
                eprintln!("[session] scrollback 导出线程启动失败: {error}");
            }
        }
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    while pending > 0 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match rx.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok((index, value)) => {
                if let Some(slot) = results.get_mut(index) {
                    *slot = Some(value);
                }
                pending -= 1;
            }
            Err(_) => break,
        }
    }
    results
}

/// 手动 Restart Session 的后台 worker 入口：调用方（UI 线程）立即返回，
/// 后台线程里做导出/编码/保存/拉起新进程。单测用同一入口验证启动不阻塞。
pub fn spawn_restart_worker<F>(work: F) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name("session-restart".into())
        .spawn(work)
}

#[derive(Clone, Copy, Debug)]
struct ExportRequest {
    history_limit: usize,
    /// 从会话剩余 cell 预算中为本请求预留的额度上限；actor/core 按自己的
    /// 实际网格尺寸再次裁剪。
    max_cells: usize,
    /// 该 pane 自己的 actor 回复等待上限（不超过整批剩余时间）。
    timeout: Duration,
}

/// 捕获调度的会话 cell 预算账本。
///
/// 发送请求前把预留从 `available` 划入 `reserved`；成功编码后按实际编码
/// 消耗把 `reserved` 转为 `encoded` 并退回未用部分；超时/错误则保留在
/// `reserved` 中不再复用（旧 actor 可能仍在按该额度构造快照）。任意时刻
/// `available + reserved + encoded == total`，因此所有在途/迟到快照与已编码
/// cell 合计不会超过会话预算。
struct CaptureCellBudget {
    total: usize,
    available: usize,
    reserved: usize,
    encoded: usize,
}

impl CaptureCellBudget {
    fn new(total: usize) -> Self {
        Self {
            total,
            available: total,
            reserved: 0,
            encoded: 0,
        }
    }

    fn available(&self) -> usize {
        self.available
    }

    fn reserve(&mut self, cells: usize) -> bool {
        if cells > self.available {
            return false;
        }
        self.available -= cells;
        self.reserved += cells;
        debug_assert_eq!(self.available + self.reserved + self.encoded, self.total);
        true
    }

    /// 成功编码后结清预留：只记实际编码消耗，未用部分退回可用余额。
    fn settle_encoded(&mut self, reserved_cells: usize, encoded_cells: usize) {
        debug_assert!(reserved_cells <= self.reserved);
        debug_assert!(encoded_cells <= reserved_cells);
        self.reserved -= reserved_cells;
        self.encoded += encoded_cells;
        self.available += reserved_cells.saturating_sub(encoded_cells);
        debug_assert_eq!(self.available + self.reserved + self.encoded, self.total);
    }
}

type CaptureExport =
    Box<dyn FnOnce(ExportRequest) -> Result<ScrollbackSnapshot, SnapshotError> + Send + 'static>;

struct CaptureTarget {
    window_index: usize,
    tab_index: usize,
    leaf_index: usize,
    pane_id: u64,
    cols: usize,
    rows: usize,
    export: CaptureExport,
}

fn snapshot_cells(snapshot: &ScrollbackSnapshot) -> usize {
    snapshot
        .history
        .len()
        .saturating_add(snapshot.visible.len())
        .saturating_mul(snapshot.cols as usize)
}

/// 从 actor 导出当前布局叶子对应的 scrollback，编码并挂回 `snapshot` 的树。
///
/// - 叶子句柄缺失/导出失败/超时：该 leaf 置 None，其它 leaf 与布局不受影响；
///   超时/失败请求的预算预留保守保留、不再复用（旧 actor 可能仍在分配）；
/// - **逐个**导出并在编码后立即释放未编码快照：发送每个请求前按剩余 leaf
///   均分剩余会话 cell 预算，预留一份有界额度作为 `max_cells`；请求的
///   `history_limit` 按该额度扣除可见屏估算后裁剪，actor/core 再按实际尺寸
///   裁剪；预算耗尽/可见屏放不下时跳过。成功编码后按实际编码消耗扣账、只
///   退回未用额度，因此所有在途/迟到未编码快照加已编码 cell 合计不超过
///   会话预算；
/// - 每个 leaf 只拿有界等待切片（按剩余 leaf 数均分且不超过
///   [`EXPORT_PER_PANE_SLICE`]，最后一个 leaf 可用剩余整批预算），慢 pane 不会
///   让后续健康 pane 在发请求前被跳过；
/// - 编码共享一个按会话预算初始化的 `ScrollbackEncodeBudget`，按窗口/标签/
///   叶子前序确定性扣账，与预留账本始终保持一致；
/// - 整批等待受 `timeout` 约束（超过后跳过剩余 leaf，布局继续）。
pub fn fill_snapshot_scrollbacks(
    snapshot: &mut SnapshotV2,
    window_handles: &[WindowExportHandles],
    history_lines: usize,
    timeout: Duration,
) -> ExportSummary {
    let mut leaf_counts: Vec<Vec<usize>> = Vec::with_capacity(snapshot.windows.len());
    let mut targets: Vec<CaptureTarget> = Vec::new();
    for (window_index, window) in snapshot.windows.iter().enumerate() {
        let handles = window_handles
            .iter()
            .find(|entry| entry.window_id == window.id);
        let mut counts = Vec::with_capacity(window.tabs.len());
        for (tab_index, tab) in window.tabs.iter().enumerate() {
            let leaves = tab.tree.leaf_count();
            counts.push(leaves);
            let tab_handles = handles.and_then(|entry| entry.tabs.get(tab_index));
            for leaf_index in 0..leaves {
                if let Some(entry) = tab_handles
                    .and_then(|leaf_handles| leaf_handles.get(leaf_index))
                    .and_then(|entry| entry.as_ref())
                {
                    let handle = entry.handle.clone();
                    targets.push(CaptureTarget {
                        window_index,
                        tab_index,
                        leaf_index,
                        pane_id: entry.pane_id,
                        cols: entry.cols.max(1),
                        rows: entry.rows.max(1),
                        export: Box::new(move |request: ExportRequest| {
                            handle.export_scrollback_with_cells_timeout(
                                request.history_limit,
                                request.max_cells,
                                request.timeout,
                            )
                        }),
                    });
                }
            }
        }
        leaf_counts.push(counts);
    }
    fill_snapshot_scrollbacks_inner(
        snapshot,
        leaf_counts,
        targets,
        history_lines,
        timeout,
        MAX_SCROLLBACK_CELLS_PER_SESSION,
        &mut |_| {},
    )
}

fn fill_snapshot_scrollbacks_inner(
    snapshot: &mut SnapshotV2,
    leaf_counts: Vec<Vec<usize>>,
    targets: Vec<CaptureTarget>,
    history_lines: usize,
    timeout: Duration,
    session_cell_budget: usize,
    on_snapshot_released: &mut dyn FnMut(usize),
) -> ExportSummary {
    let mut blobs: Vec<Vec<Vec<Option<ScrollbackBlob>>>> = leaf_counts
        .iter()
        .map(|tabs| {
            tabs.iter()
                .map(|&leaves| (0..leaves).map(|_| None).collect())
                .collect()
        })
        .collect();
    let mut encode_budget = ScrollbackEncodeBudget::with_limit_cells(session_cell_budget);
    let mut cell_budget = CaptureCellBudget::new(session_cell_budget);
    let mut summary = ExportSummary::default();
    let deadline = Instant::now() + timeout;
    let total_targets = targets.len();

    for (target_index, target) in targets.into_iter().enumerate() {
        let available_cells = cell_budget.available();
        if available_cells == 0 {
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 跳过（会话 cell 预算已耗尽）",
                target.pane_id
            );
            continue;
        }
        let cols = target.cols.max(1);
        let rows = target.rows.max(1);
        let visible_cells = cols.saturating_mul(rows);
        if visible_cells > available_cells {
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 跳过（可见屏 {} cells 超出剩余预算 {} cells）",
                target.pane_id, visible_cells, available_cells
            );
            continue;
        }
        // 每个请求只预留剩余预算中公平分得的一份，超时/失败不回收时后续
        // pane 仍非零可用，不会让排在前面的慢/失败 pane 吃掉整个会话预算。
        let remaining_targets = total_targets.saturating_sub(target_index).max(1);
        let allowance = if remaining_targets <= 1 {
            available_cells
        } else {
            available_cells / remaining_targets
        };
        if allowance == 0 || visible_cells > allowance {
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 跳过（可见屏 {} cells 超出当前预留份额 {} cells / 剩余预算 {} cells）",
                target.pane_id, visible_cells, allowance, available_cells
            );
            continue;
        }
        let allowed_history = (allowance - visible_cells) / cols;
        let requested_limit = history_lines.min(allowed_history);
        let remaining_wait = deadline.saturating_duration_since(Instant::now());
        if remaining_wait.is_zero() {
            summary.timed_out += 1;
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 导出超时（整批预算 {}ms），跳过",
                target.pane_id,
                timeout.as_millis()
            );
            continue;
        }
        // 非末尾 leaf 只拿整批剩余时间里公平分得的一段、且不超过固定上限；
        // 这样排第一的卡死 pane 不会在发请求后吃光整批时间，后续健康 pane
        // 仍有窗口被导出。末尾 leaf 没有后继，可用完整剩余预算。
        let pane_wait = if remaining_targets <= 1 {
            remaining_wait
        } else {
            let fair_share = remaining_wait
                / u32::try_from(remaining_targets).unwrap_or(u32::MAX);
            fair_share.min(EXPORT_PER_PANE_SLICE)
        };
        let pane_wait = if pane_wait.is_zero() {
            remaining_wait.min(Duration::from_millis(1))
        } else {
            pane_wait
        };
        let outer_wait = if remaining_targets <= 1 {
            remaining_wait
        } else {
            let grace = EXPORT_REPLY_GRACE.min(pane_wait / 4);
            pane_wait
                .saturating_add(grace)
                .min(remaining_wait)
        };
        let reservation = allowance;
        if !cell_budget.reserve(reservation) {
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 跳过（无法预留 {} cells）",
                target.pane_id, reservation
            );
            continue;
        }
        let request = ExportRequest {
            history_limit: requested_limit,
            max_cells: reservation,
            timeout: pane_wait,
        };
        let export = target.export;
        let job = Box::new(move || export(request));
        let results = run_bounded_exports(vec![job], outer_wait);
        let Some(result) = results.into_iter().next().flatten() else {
            summary.timed_out += 1;
            summary.dropped += 1;
            // 旧 actor 可能仍在按预留额度构造快照，预留保守保留不回收。
            eprintln!(
                "[session] pane={} scrollback 导出超时（单 pane 切片 {}ms / 整批预算 {}ms，预留 {} cells 不回收），跳过",
                target.pane_id,
                pane_wait.as_millis(),
                timeout.as_millis(),
                reservation
            );
            continue;
        };
        let exported = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                summary.dropped += 1;
                // 错误/超时保守保留预留（actor 可能仍在捕获或迟到的回复被丢弃）。
                eprintln!(
                    "[session] pane={} scrollback 导出失败，跳过（预留 {} cells 不回收）: {error}",
                    target.pane_id, reservation
                );
                continue;
            }
        };
        let history_len = exported.history.len();
        let visible_len = exported.visible.len();
        let cells = snapshot_cells(&exported);
        if cells > reservation {
            summary.dropped += 1;
            drop(exported);
            on_snapshot_released(cells);
            eprintln!(
                "[session] pane={} scrollback 丢弃（快照 {} cells 超出预留 {} cells，预留不回收）",
                target.pane_id, cells, reservation
            );
            continue;
        }
        let consumed_before = encode_budget.consumed();
        let encoded = ScrollbackBlob::encode(&exported, &mut encode_budget);
        drop(exported);
        on_snapshot_released(cells);
        match encoded {
            Ok(blob) => {
                let used = encode_budget.consumed().saturating_sub(consumed_before);
                debug_assert!(used <= reservation);
                cell_budget.settle_encoded(reservation, used);
                debug_assert_eq!(cell_budget.encoded, encode_budget.consumed());
                eprintln!(
                    "[session] pane={} scrollback: history={} visible={} truncated={} bytes={}",
                    target.pane_id,
                    history_len,
                    visible_len,
                    blob.truncated_history,
                    blob.data.len()
                );
                summary.exported += 1;
                if let Some(slot) = blobs
                    .get_mut(target.window_index)
                    .and_then(|tabs| tabs.get_mut(target.tab_index))
                    .and_then(|leaves| leaves.get_mut(target.leaf_index))
                {
                    *slot = Some(blob);
                }
            }
            Err(error) => {
                summary.dropped += 1;
                // 编码失败同样保守保留预留，不把额度借给后续 pane。
                eprintln!(
                    "[session] pane={} scrollback 丢弃（编码失败，预留 {} cells 不回收）: {error}",
                    target.pane_id, reservation
                );
            }
        }
    }

    for (window_index, window) in snapshot.windows.iter_mut().enumerate() {
        for (tab_index, tab) in window.tabs.iter_mut().enumerate() {
            let tab_blobs = &blobs[window_index][tab_index];
            if !tab.tree.attach_scrollbacks(tab_blobs) {
                let dropped = tab_blobs.iter().filter(|blob| blob.is_some()).count();
                summary.dropped += dropped;
                eprintln!(
                    "[session] scrollback 叶子数不一致（{} != {}），标签 {:?} 本次不保存历史",
                    tab_blobs.len(),
                    tab.tree.leaf_count(),
                    tab.title
                );
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{TabSnapshot, Tree, WindowGeometry, WindowSnapshot};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn async_export_start_does_not_block_and_stalled_job_is_bounded() {
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<Vec<Option<u32>>>();
        let stalled: Box<dyn FnOnce() -> u32 + Send + 'static> = Box::new(move || {
            let _ = started_tx.send(());
            // 模拟一个“接收了请求但迟迟不回复”的 pane actor。
            std::thread::sleep(Duration::from_millis(1200));
            2
        });
        let good: Box<dyn FnOnce() -> u32 + Send + 'static> = Box::new(|| 1);
        let spawn_started = Instant::now();
        spawn_restart_worker(move || {
            let results = run_bounded_exports(vec![good, stalled], Duration::from_millis(300));
            let _ = done_tx.send(results);
        })
        .expect("spawn restart worker");
        // UI 线程只负责启动后台重启 worker，必须立即返回，不等卡住的 pane。
        assert!(
            spawn_started.elapsed() < Duration::from_millis(250),
            "starting background export blocked caller: {:?}",
            spawn_started.elapsed()
        );
        assert!(started_rx.recv_timeout(Duration::from_millis(800)).is_ok());
        let results = done_rx
            .recv_timeout(Duration::from_millis(1100))
            .expect("bounded export completes before stalled job");
        assert_eq!(results[0], Some(1), "healthy pane export kept");
        assert_eq!(results[1], None, "stalled pane export dropped at budget");
    }

    #[test]
    fn bounded_exports_preserve_input_order() {
        let jobs: Vec<Box<dyn FnOnce() -> usize + Send + 'static>> = (0..8)
            .map(|index| {
                let job: Box<dyn FnOnce() -> usize + Send + 'static> = Box::new(move || {
                    std::thread::sleep(Duration::from_millis((8 - index) as u64 * 2));
                    index
                });
                job
            })
            .collect();
        let results = run_bounded_exports(jobs, Duration::from_secs(1));
        let values: Vec<Option<usize>> = results;
        assert_eq!(values, (0..8).map(Some).collect::<Vec<_>>());
    }

    #[derive(Default)]
    struct CaptureProbe {
        live: AtomicUsize,
        peak: AtomicUsize,
        /// (pane_id, history_limit, max_cells)
        requests: Mutex<Vec<(u64, usize, usize)>>,
    }

    impl CaptureProbe {
        fn produced(&self, cells: usize) {
            let live = self.live.fetch_add(cells, Ordering::SeqCst) + cells;
            self.peak.fetch_max(live, Ordering::SeqCst);
        }

        fn released(&self, cells: usize) {
            self.live.fetch_sub(cells, Ordering::SeqCst);
        }
    }

    fn fake_snapshot(
        cols: usize,
        rows: usize,
        actual_history: usize,
        requested_limit: usize,
    ) -> ScrollbackSnapshot {
        let kept = actual_history.min(requested_limit);
        let make_line = |ch: char| xtervo_core::LineSnapshot {
            cells: (0..cols)
                .map(|_| xtervo_core::CellSnapshot {
                    ch,
                    ..xtervo_core::CellSnapshot::default()
                })
                .collect(),
            zerowidth: Vec::new(),
        };
        ScrollbackSnapshot {
            version: xtervo_core::SNAPSHOT_VERSION,
            cols: cols as u16,
            rows: rows as u16,
            history_limit: kept,
            truncated_history: actual_history.saturating_sub(kept),
            history: (0..kept).map(|_| make_line('h')).collect(),
            visible: (0..rows).map(|_| make_line('v')).collect(),
            cursor: xtervo_core::CursorSnapshot {
                row: 0,
                col: 0,
                pending_wrap: false,
            },
        }
    }

    fn snapshot_with_tabs(count: usize) -> SnapshotV2 {
        let tabs = (0..count)
            .map(|index| TabSnapshot {
                title: format!("t{index}"),
                focused: 0,
                pinned: false,
                title_locked: false,
                tree: Tree::Leaf {
                    cwd: None,
                    profile_id: None,
                    scrollback: None,
                },
            })
            .collect();
        SnapshotV2::new(vec![WindowSnapshot {
            id: 1,
            geometry: WindowGeometry::UNKNOWN,
            maximized: false,
            active_tab: 0,
            tabs,
        }])
    }

    #[allow(clippy::too_many_arguments)]
    fn fake_target_with_actual_dims(
        tab_index: usize,
        pane_id: u64,
        planned_cols: usize,
        planned_rows: usize,
        actual_cols: usize,
        actual_rows: usize,
        actual_history: usize,
        fail: bool,
        delay: Duration,
        probe: &Arc<CaptureProbe>,
    ) -> CaptureTarget {
        let probe = probe.clone();
        CaptureTarget {
            window_index: 0,
            tab_index,
            leaf_index: 0,
            pane_id,
            cols: planned_cols,
            rows: planned_rows,
            export: Box::new(move |request: ExportRequest| {
                probe.requests.lock().unwrap().push((
                    pane_id,
                    request.history_limit,
                    request.max_cells,
                ));
                std::thread::sleep(delay);
                if fail {
                    return Err(SnapshotError::PaneUnavailable);
                }
                // 模拟 actor/core：按实际网格尺寸与请求携带的 max_cells 裁剪历史。
                let visible_cells = actual_cols.saturating_mul(actual_rows);
                if visible_cells > request.max_cells {
                    return Err(SnapshotError::CellBudgetExceeded {
                        limit: request.max_cells,
                        required: visible_cells,
                    });
                }
                let allowed_history = if actual_cols == 0 {
                    0
                } else {
                    (request.max_cells - visible_cells) / actual_cols
                };
                let effective_limit = request.history_limit.min(allowed_history);
                let snapshot = fake_snapshot(
                    actual_cols,
                    actual_rows,
                    actual_history,
                    effective_limit,
                );
                probe.produced(snapshot_cells(&snapshot));
                Ok(snapshot)
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fake_target(
        tab_index: usize,
        pane_id: u64,
        cols: usize,
        rows: usize,
        actual_history: usize,
        fail: bool,
        delay: Duration,
        probe: &Arc<CaptureProbe>,
    ) -> CaptureTarget {
        fake_target_with_actual_dims(
            tab_index,
            pane_id,
            cols,
            rows,
            cols,
            rows,
            actual_history,
            fail,
            delay,
            probe,
        )
    }

    #[test]
    fn peak_captured_cells_are_bounded_and_healthy_panes_captured() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(4);
        let leaf_counts = vec![vec![1; 4]];
        // 预算 60 cells；每个 pane 可见 4 cells、最多 10 行历史（44 cells）。
        // 旧实现会并发导出 4 份完整快照（176 cells）；现在每个请求先按剩余 leaf
        // 预留公平份额（15/16/16/16）：分别裁剪到 2/3/3/3 行历史，
        // 合计 12+16+16+16=60 cells，全部健康 pane 都能导出且峰值不超预算。
        let targets: Vec<CaptureTarget> = (0..4)
            .map(|index| {
                fake_target(
                    index,
                    100 + index as u64,
                    4,
                    1,
                    10,
                    false,
                    Duration::from_millis(10),
                    &probe,
                )
            })
            .collect();
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            targets,
            10,
            Duration::from_secs(1),
            60,
            &mut |cells| release_probe.released(cells),
        );
        assert!(
            probe.peak.load(Ordering::SeqCst) <= 60,
            "peak in-flight captured cells exceeded budget: {}",
            probe.peak.load(Ordering::SeqCst)
        );
        assert_eq!(probe.live.load(Ordering::SeqCst), 0, "all snapshots released");
        assert_eq!(summary.exported, 4);
        assert_eq!(summary.dropped, 0);
        assert_eq!(summary.timed_out, 0);
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(
            requests,
            vec![
                (100, 2, 15),
                (101, 3, 16),
                (102, 3, 16),
                (103, 3, 16)
            ]
        );
        // 成功编码后退回未用额度会重新进入后续 pane 的预留；这里断言的是
        // 每份预留与同时在途/已编码合计不超 60（见上方 peak 断言与请求序列）。
        assert!(requests.iter().all(|request| request.2 <= 60));
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs.iter().all(Option::is_some));
        let decoded = blobs
            .iter()
            .map(|blob| {
                blob.as_ref()
                    .unwrap()
                    .decode(&mut crate::session::ScrollbackDecodeBudget::new())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(decoded[0].history.len(), 2);
        assert_eq!(decoded[1].history.len(), 3, "history capped to fair share");
        assert_eq!(decoded[2].history.len(), 3);
        assert_eq!(decoded[3].history.len(), 3);
        assert!(decoded.iter().all(|entry| entry.visible.len() == 1));
    }

    #[test]
    fn failed_or_oversized_pane_does_not_starve_later_healthy_panes() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(3);
        let leaf_counts = vec![vec![1; 3]];
        // pane0 可见 6 cells，预留公平份额 16 后导出失败；失败请求的预留保守
        // 不回收（actor 可能仍在捕获），pane1 仍按剩余预算的公平份额拿到非零
        // 历史（3 行）；pane2 可见屏 16 cells 占满自己的 18 cells 份额，只保留
        // 可见屏（history_limit=0）。
        let targets = vec![
            fake_target(
                0,
                200,
                6,
                1,
                7,
                true,
                Duration::from_millis(10),
                &probe,
            ),
            fake_target(
                1,
                201,
                4,
                1,
                10,
                false,
                Duration::from_millis(10),
                &probe,
            ),
            fake_target(
                2,
                202,
                16,
                1,
                10,
                false,
                Duration::from_millis(10),
                &probe,
            ),
        ];
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            targets,
            10,
            Duration::from_secs(1),
            50,
            &mut |cells| release_probe.released(cells),
        );
        assert_eq!(summary.exported, 2);
        assert_eq!(summary.dropped, 1);
        assert!(probe.peak.load(Ordering::SeqCst) <= 50);
        assert_eq!(probe.live.load(Ordering::SeqCst), 0);
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(requests, vec![(200, 1, 16), (201, 3, 17), (202, 0, 18)]);
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_none());
        let healthy = blobs[1]
            .as_ref()
            .unwrap()
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .unwrap();
        assert_eq!(healthy.history.len(), 3, "healthy pane keeps non-zero share");
        let tight = blobs[2]
            .as_ref()
            .unwrap()
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .unwrap();
        assert!(tight.history.is_empty());
        assert_eq!(tight.visible.len(), 1);
    }

    #[test]
    fn oversized_visible_screen_is_skipped_without_export() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(2);
        let leaf_counts = vec![vec![1; 2]];
        // pane0 可见屏 8x4=32 cells > 预算 30，必须不启动导出；
        // pane1 健康（4+5*4=24），正常捕获。
        let targets = vec![
            fake_target(
                0,
                300,
                8,
                4,
                5,
                false,
                Duration::from_millis(1),
                &probe,
            ),
            fake_target(
                1,
                301,
                4,
                1,
                5,
                false,
                Duration::from_millis(1),
                &probe,
            ),
        ];
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            targets,
            5,
            Duration::from_secs(1),
            30,
            &mut |cells| release_probe.released(cells),
        );
        assert_eq!(summary.exported, 1);
        assert_eq!(summary.dropped, 1);
        assert_eq!(probe.requests.lock().unwrap().clone(), vec![(301, 5, 30)]);
        assert!(probe.peak.load(Ordering::SeqCst) <= 30);
        assert_eq!(probe.live.load(Ordering::SeqCst), 0);
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_none());
        assert!(blobs[1].is_some());
    }

    #[test]
    fn stalled_first_pane_does_not_starve_healthy_second_pane() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(2);
        let leaf_counts = vec![vec![1; 2]];
        let stall = Duration::from_millis(1200);
        let batch_timeout = Duration::from_millis(400);
        // 排第一的 pane 卡住（模拟 actor 迟迟不回复，超过整批 400ms 预算）；
        // 排第二的健康 pane 必须在整批预算内仍被导出且 blob 可解码恢复。
        let targets = vec![
            fake_target(
                0,
                400,
                4,
                1,
                10,
                false,
                stall,
                &probe,
            ),
            fake_target(
                1,
                401,
                4,
                1,
                10,
                false,
                Duration::from_millis(1),
                &probe,
            ),
        ];
        let release_probe = probe.clone();
        let started = Instant::now();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            targets,
            10,
            batch_timeout,
            1000,
            &mut |cells| release_probe.released(cells),
        );
        let elapsed = started.elapsed();
        assert_eq!(summary.exported, 1, "healthy second pane exported");
        assert_eq!(summary.dropped, 1, "stalled first pane dropped");
        assert_eq!(summary.timed_out, 1, "stalled first pane timed out");
        assert!(
            elapsed < Duration::from_millis(900),
            "capture waited for stalled pane instead of bounded slice: {elapsed:?}"
        );
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "healthy pane request must be sent: {requests:?}");
        assert_eq!(requests[0], (400, 10, 500));
        assert_eq!(requests[1], (401, 10, 500));
        assert!(
            requests[0].2 + requests[1].2 <= 1000,
            "timed-out reservation must not be reused: {requests:?}"
        );
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_none(), "stalled first pane has no blob");
        let healthy = blobs[1]
            .as_ref()
            .expect("healthy second pane blob must be present")
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .expect("healthy second pane blob must decode");
        assert_eq!(healthy.history.len(), 10);
        assert_eq!(healthy.visible.len(), 1);
    }

    /// 模拟“请求已超时、但旧 actor 仍在后台捕获”的导出：阻塞到后续 pane
    /// 放行后，按请求携带的 `max_cells` 预留额度分配满额快照。
    fn late_allocating_target(
        tab_index: usize,
        pane_id: u64,
        gate_rx: mpsc::Receiver<()>,
        allocated_tx: mpsc::Sender<()>,
        release_rx: mpsc::Receiver<()>,
        done_tx: mpsc::Sender<()>,
        probe: &Arc<CaptureProbe>,
    ) -> CaptureTarget {
        let probe = probe.clone();
        CaptureTarget {
            window_index: 0,
            tab_index,
            leaf_index: 0,
            pane_id,
            cols: 1,
            rows: 1,
            export: Box::new(move |request: ExportRequest| {
                probe.requests.lock().unwrap().push((
                    pane_id,
                    request.history_limit,
                    request.max_cells,
                ));
                gate_rx
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| SnapshotError::PaneUnavailable)?;
                let snapshot = fake_snapshot(
                    1,
                    1,
                    request.max_cells.saturating_sub(1),
                    request.max_cells.saturating_sub(1),
                );
                let cells = snapshot_cells(&snapshot);
                assert_eq!(
                    cells, request.max_cells,
                    "timed-out actor allocates its full requested allowance"
                );
                probe.produced(cells);
                let _ = allocated_tx.send(());
                if release_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                    probe.released(cells);
                    let _ = done_tx.send(());
                    return Err(SnapshotError::PaneUnavailable);
                }
                probe.released(cells);
                let _ = done_tx.send(());
                Ok(snapshot)
            }),
        }
    }

    #[test]
    fn timed_out_export_reservation_is_not_reused_and_healthy_pane_exports() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(2);
        let leaf_counts = vec![vec![1, 1]];
        let budget = 100usize;
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (allocated_tx, allocated_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let first = late_allocating_target(
            0,
            600,
            gate_rx,
            allocated_tx,
            release_rx,
            done_tx,
            &probe,
        );
        let probe_second = probe.clone();
        let second = CaptureTarget {
            window_index: 0,
            tab_index: 1,
            leaf_index: 0,
            pane_id: 601,
            cols: 1,
            rows: 1,
            export: Box::new(move |request: ExportRequest| {
                probe_second.requests.lock().unwrap().push((
                    601,
                    request.history_limit,
                    request.max_cells,
                ));
                // 调度器已超时并进入本 pane；放行旧 actor，让它在本 pane 在途时
                // 才完成满额分配。
                gate_tx.send(()).map_err(|_| SnapshotError::PaneUnavailable)?;
                allocated_rx
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| SnapshotError::PaneUnavailable)?;
                let snapshot = fake_snapshot(1, 1, 3, request.history_limit.min(3));
                let cells = snapshot_cells(&snapshot);
                assert!(cells <= request.max_cells);
                probe_second.produced(cells);
                let _ = release_tx.send(());
                Ok(snapshot)
            }),
        };
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            vec![first, second],
            1000,
            Duration::from_millis(2000),
            budget,
            &mut |cells| release_probe.released(cells),
        );
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("timed-out actor finished its late allocation");
        assert_eq!(summary.exported, 1);
        assert_eq!(summary.dropped, 1);
        assert_eq!(summary.timed_out, 1);
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        let reserved_first = requests[0].2;
        let reserved_second = requests[1].2;
        assert!(reserved_first > 0 && reserved_second > 0);
        assert!(
            reserved_first + reserved_second <= budget,
            "late reservation reused by next pane: {requests:?}, budget={budget}"
        );
        assert!(
            probe.peak.load(Ordering::SeqCst) <= budget,
            "concurrent late + healthy capture exceeded budget: {} > {budget}",
            probe.peak.load(Ordering::SeqCst)
        );
        assert_eq!(probe.live.load(Ordering::SeqCst), 0, "all snapshots released");
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_none(), "timed-out first pane has no blob");
        let healthy = blobs[1]
            .as_ref()
            .expect("healthy second pane blob must be present")
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .expect("healthy second pane blob must decode");
        assert_eq!(healthy.history.len(), 3);
        assert_eq!(healthy.visible.len(), 1);
    }

    #[test]
    fn sequence_of_timeouts_cannot_exceed_concurrent_allocation_budget() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(3);
        let leaf_counts = vec![vec![1, 1, 1]];
        let budget = 90usize;
        let (gate0_tx, gate0_rx) = mpsc::channel::<()>();
        let (gate1_tx, gate1_rx) = mpsc::channel::<()>();
        let (allocated0_tx, allocated0_rx) = mpsc::channel::<()>();
        let (allocated1_tx, allocated1_rx) = mpsc::channel::<()>();
        let (release0_tx, release0_rx) = mpsc::channel::<()>();
        let (release1_tx, release1_rx) = mpsc::channel::<()>();
        let (done0_tx, done0_rx) = mpsc::channel::<()>();
        let (done1_tx, done1_rx) = mpsc::channel::<()>();
        let first = late_allocating_target(
            0,
            700,
            gate0_rx,
            allocated0_tx,
            release0_rx,
            done0_tx,
            &probe,
        );
        let second = late_allocating_target(
            1,
            701,
            gate1_rx,
            allocated1_tx,
            release1_rx,
            done1_tx,
            &probe,
        );
        let probe_healthy = probe.clone();
        let healthy = CaptureTarget {
            window_index: 0,
            tab_index: 2,
            leaf_index: 0,
            pane_id: 702,
            cols: 1,
            rows: 1,
            export: Box::new(move |request: ExportRequest| {
                probe_healthy.requests.lock().unwrap().push((
                    702,
                    request.history_limit,
                    request.max_cells,
                ));
                gate0_tx.send(()).map_err(|_| SnapshotError::PaneUnavailable)?;
                gate1_tx.send(()).map_err(|_| SnapshotError::PaneUnavailable)?;
                allocated0_rx
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| SnapshotError::PaneUnavailable)?;
                allocated1_rx
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| SnapshotError::PaneUnavailable)?;
                // 两个超时旧 actor 都完成满额分配后，健康 pane 同时分配自己的
                // 满额快照，制造所有超时预留与实际分配重叠的最坏交错。
                let snapshot = fake_snapshot(
                    1,
                    1,
                    request.max_cells.saturating_sub(1),
                    request.max_cells.saturating_sub(1),
                );
                let cells = snapshot_cells(&snapshot);
                assert_eq!(cells, request.max_cells);
                probe_healthy.produced(cells);
                let _ = release0_tx.send(());
                let _ = release1_tx.send(());
                Ok(snapshot)
            }),
        };
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            vec![first, second, healthy],
            1000,
            Duration::from_millis(2000),
            budget,
            &mut |cells| release_probe.released(cells),
        );
        done0_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first timed-out actor finished");
        done1_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second timed-out actor finished");
        assert_eq!(summary.exported, 1);
        assert_eq!(summary.dropped, 2);
        assert_eq!(summary.timed_out, 2);
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        let total_requested: usize = requests.iter().map(|request| request.2).sum();
        assert!(
            total_requested <= budget,
            "timeout sequence reused reservations: {requests:?}, budget={budget}"
        );
        let peak = probe.peak.load(Ordering::SeqCst);
        assert!(
            peak <= budget,
            "concurrent allocations exceeded budget: {peak} > {budget}"
        );
        assert!(
            peak > budget / 2,
            "test did not exercise overlapping late allocations: peak={peak}"
        );
        assert_eq!(probe.live.load(Ordering::SeqCst), 0, "all snapshots released");
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_none());
        assert!(blobs[1].is_none());
        let healthy = blobs[2]
            .as_ref()
            .expect("healthy third pane blob must be present")
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .expect("healthy third pane blob must decode");
        assert_eq!(healthy.history.len(), 29);
        assert_eq!(healthy.visible.len(), 1);
    }

    #[test]
    fn widened_pane_caps_history_to_requested_cell_budget() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(1);
        let leaf_counts = vec![vec![1]];
        // 计划时 UI 看到 4x1、预算 60：按旧尺寸算出 history_limit=10，
        // 以为 44 cells；实际捕获时 pane 已变宽到 8x1，若仍按 10 行历史会占
        // 88 cells 超预算。请求携带 max_cells=60，actor/core 必须裁剪到 6 行
        // 历史（8 * (6+1) = 56 cells <= 60）。
        let target = fake_target_with_actual_dims(
            0,
            500,
            4,
            1,
            8,
            1,
            10,
            false,
            Duration::from_millis(1),
            &probe,
        );
        let release_probe = probe.clone();
        let summary = fill_snapshot_scrollbacks_inner(
            &mut snapshot,
            leaf_counts,
            vec![target],
            10,
            Duration::from_secs(1),
            60,
            &mut |cells| release_probe.released(cells),
        );
        assert_eq!(summary.exported, 1);
        assert_eq!(summary.dropped, 0);
        assert_eq!(probe.requests.lock().unwrap().clone(), vec![(500, 10, 60)]);
        assert!(
            probe.peak.load(Ordering::SeqCst) <= 60,
            "widened pane exceeded session cell budget: {}",
            probe.peak.load(Ordering::SeqCst)
        );
        assert_eq!(probe.live.load(Ordering::SeqCst), 0);
        let scrollbacks = snapshot.windows[0].tabs[0].tree.leaf_scrollbacks();
        let blob = scrollbacks[0].as_ref().expect("blob present");
        let decoded = blob
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .expect("decode");
        assert_eq!((decoded.cols, decoded.rows), (8, 1));
        assert_eq!(decoded.history.len(), 6);
        assert_eq!(decoded.visible.len(), 1);
        let cells = (decoded.history.len() + decoded.visible.len()) * decoded.cols as usize;
        assert!(cells <= 60, "decoded cells {cells} exceeded budget 60");
    }
}
