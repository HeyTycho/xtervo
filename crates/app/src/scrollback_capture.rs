// SPDX-License-Identifier: GPL-3.0-only
//! Manual Restart Session / clean-exit scrollback capture.
//!
//! 手动重启原先在 UI 线程逐个 pane 同步等 actor 回复（2s 超时/个）再同步
//! gzip；25 个卡住的 actor 可冻结窗口约 50 秒。这里把导出做成：
//! - 布局/cwd/Profile 与可跨线程的 [`ScrollbackExportHandle`] 在 UI 线程快速
//!   收集（不碰 actor）；
//! - 每个 leaf 的导出在后台线程执行，整批共享一个有界等待时间，超时的 leaf
//!   只丢自己的历史，布局继续；
//! - 捕获按会话 cell 预算逐个进行：请求历史行数前先扣除可见屏估算，预算
//!   耗尽/可见屏放不下时跳过，未编码快照任一时刻最多一份；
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

type CaptureExport =
    Box<dyn FnOnce(usize) -> Result<ScrollbackSnapshot, SnapshotError> + Send + 'static>;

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
/// - **逐个**导出并在编码后立即释放未编码快照：请求的 `history_limit` 按当前
///   剩余会话 cell 预算扣除可见屏估算后裁剪，预算耗尽或可见屏放不下时跳过，
///   因此任一时刻最多一份在途未编码快照且不超过剩余预算；
/// - 编码共享一个 `ScrollbackEncodeBudget`，按窗口/标签/叶子前序确定性扣账；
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
                        export: Box::new(move |limit| handle.export_scrollback(limit)),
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
    let mut encode_budget = ScrollbackEncodeBudget::new();
    let mut planned_remaining = session_cell_budget;
    let mut summary = ExportSummary::default();
    let deadline = Instant::now() + timeout;

    for mut target in targets {
        if planned_remaining == 0 {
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
        if visible_cells > planned_remaining {
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 跳过（可见屏 {} cells 超出剩余预算 {} cells）",
                target.pane_id, visible_cells, planned_remaining
            );
            continue;
        }
        let allowed_history = (planned_remaining - visible_cells) / cols;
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
        let export = target.export;
        let job = Box::new(move || export(requested_limit));
        let results = run_bounded_exports(vec![job], remaining_wait);
        let Some(result) = results.into_iter().next().flatten() else {
            summary.timed_out += 1;
            summary.dropped += 1;
            eprintln!(
                "[session] pane={} scrollback 导出超时（整批预算 {}ms），跳过",
                target.pane_id,
                timeout.as_millis()
            );
            continue;
        };
        let exported = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                summary.dropped += 1;
                eprintln!(
                    "[session] pane={} scrollback 导出失败，跳过: {error}",
                    target.pane_id
                );
                continue;
            }
        };
        let history_len = exported.history.len();
        let visible_len = exported.visible.len();
        let cells = snapshot_cells(&exported);
        let consumed_before = encode_budget.consumed();
        let encoded = ScrollbackBlob::encode(&exported, &mut encode_budget);
        drop(exported);
        on_snapshot_released(cells);
        match encoded {
            Ok(blob) => {
                let used = encode_budget.consumed().saturating_sub(consumed_before);
                planned_remaining = planned_remaining.saturating_sub(used);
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
                eprintln!(
                    "[session] pane={} scrollback 丢弃（编码失败）: {error}",
                    target.pane_id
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
        requests: Mutex<Vec<(u64, usize)>>,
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
        let probe = probe.clone();
        CaptureTarget {
            window_index: 0,
            tab_index,
            leaf_index: 0,
            pane_id,
            cols,
            rows,
            export: Box::new(move |requested_limit| {
                probe
                    .requests
                    .lock()
                    .unwrap()
                    .push((pane_id, requested_limit));
                std::thread::sleep(delay);
                if fail {
                    return Err(SnapshotError::PaneUnavailable);
                }
                let snapshot = fake_snapshot(cols, rows, actual_history, requested_limit);
                probe.produced(snapshot_cells(&snapshot));
                Ok(snapshot)
            }),
        }
    }

    #[test]
    fn peak_captured_cells_are_bounded_and_healthy_panes_captured() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(4);
        let leaf_counts = vec![vec![1; 4]];
        // 预算 60 cells；每个 pane 可见 4 cells、最多 10 行历史（44 cells）。
        // 旧实现会并发导出 4 份完整快照（176 cells）；新实现按剩余预算裁剪：
        // pane0 44 + pane1 16 = 60，后续 pane 停止。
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
        assert_eq!(summary.exported, 2);
        assert_eq!(summary.dropped, 2);
        assert_eq!(summary.timed_out, 0);
        let requests = probe.requests.lock().unwrap().clone();
        assert_eq!(requests, vec![(100, 10), (101, 3)]);
        let blobs = snapshot.windows[0]
            .tabs
            .iter()
            .map(|tab| tab.tree.leaf_scrollbacks()[0].clone())
            .collect::<Vec<_>>();
        assert!(blobs[0].is_some());
        assert!(blobs[1].is_some());
        assert!(blobs[2].is_none());
        assert!(blobs[3].is_none());
        let first = blobs[0]
            .as_ref()
            .unwrap()
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .unwrap();
        assert_eq!(first.history.len(), 10);
        assert_eq!(first.visible.len(), 1);
        let second = blobs[1]
            .as_ref()
            .unwrap()
            .decode(&mut crate::session::ScrollbackDecodeBudget::new())
            .unwrap();
        assert_eq!(second.history.len(), 3, "history capped to remaining budget");
        assert_eq!(second.visible.len(), 1, "visible screen preserved");
    }

    #[test]
    fn failed_or_oversized_pane_does_not_starve_later_healthy_panes() {
        let probe = Arc::new(CaptureProbe::default());
        let mut snapshot = snapshot_with_tabs(3);
        let leaf_counts = vec![vec![1; 3]];
        // pane0 可见 6 cells + 7 行历史 = 48/50 cells，但导出失败；
        // 释放它的预算后 pane1 必须仍能拿到完整 10 行历史；
        // pane2 只剩 6 cells，只能保留可见屏（history_limit=0）。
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
                4,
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
        assert_eq!(requests, vec![(200, 7), (201, 10), (202, 0)]);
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
        assert_eq!(healthy.history.len(), 10);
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
        assert_eq!(probe.requests.lock().unwrap().clone(), vec![(301, 5)]);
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
}
