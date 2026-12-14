// SPDX-License-Identifier: GPL-3.0-only
//! Manual Restart Session / clean-exit scrollback capture.
//!
//! 手动重启原先在 UI 线程逐个 pane 同步等 actor 回复（2s 超时/个）再同步
//! gzip；25 个卡住的 actor 可冻结窗口约 50 秒。这里把导出做成：
//! - 布局/cwd/Profile 与可跨线程的 [`ScrollbackExportHandle`] 在 UI 线程快速
//!   收集（不碰 actor）；
//! - 每个 leaf 的导出在独立线程里并发执行，整批共享一个有界等待时间，超时
//!   的 leaf 只丢自己的历史，布局继续；
//! - `ScrollbackBlob::encode`（JSON + gzip + base64）与共享 session 预算在
//!   后台线程执行（clean exit 则在退出线程执行），不占 UI 线程。
//!
//! clean-exit 仍走同一套捕获/编码流程，保证 opt-in 开启时正常退出写出的
//! scrollback 与之前语义一致。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use xtervo_core::{ScrollbackExportHandle, ScrollbackSnapshot, SnapshotError};

use crate::session::{ScrollbackBlob, ScrollbackEncodeBudget, SnapshotV2};

/// 一次会话捕获允许等待所有 scrollback 导出的总墙钟上限。
///
/// 每个 pane 的 actor 回复自身超时仍是 2s；这里并行发请求，因此 25 个卡住
/// 的 actor 最多等约 2s（而不是串行 50s），且手动重启时这段等待在后台线程。
pub const EXPORT_WAIT_BUDGET: Duration = Duration::from_secs(2);

/// 单个 leaf 的可跨线程导出句柄（带 PaneId 仅用于日志）。
#[derive(Clone)]
pub struct LeafExportHandle {
    pub pane_id: u64,
    pub handle: ScrollbackExportHandle,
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

/// 从 actor 导出当前布局叶子对应的 scrollback，编码并挂回 `snapshot` 的树。
///
/// - 叶子句柄缺失/导出失败/超时：该 leaf 置 None，其它 leaf 与布局不受影响；
/// - 编码共享一个 `ScrollbackEncodeBudget`，按窗口/标签/叶子前序确定性扣账；
/// - 整批等待受 `timeout` 约束（无界 actor 不会把捕获拖成串行 N×2s）。
pub fn fill_snapshot_scrollbacks(
    snapshot: &mut SnapshotV2,
    window_handles: &[WindowExportHandles],
    history_lines: usize,
    timeout: Duration,
) -> ExportSummary {
    struct Target {
        window_index: usize,
        tab_index: usize,
        leaf_index: usize,
        pane_id: u64,
        handle: ScrollbackExportHandle,
    }

    let mut leaf_counts: Vec<Vec<usize>> = Vec::with_capacity(snapshot.windows.len());
    let mut targets: Vec<Target> = Vec::new();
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
                    targets.push(Target {
                        window_index,
                        tab_index,
                        leaf_index,
                        pane_id: entry.pane_id,
                        handle: entry.handle.clone(),
                    });
                }
            }
        }
        leaf_counts.push(counts);
    }

    let jobs: Vec<Box<dyn FnOnce() -> Result<ScrollbackSnapshot, SnapshotError> + Send + 'static>> =
        targets
            .iter()
            .map(|target| {
                let handle = target.handle.clone();
                let job: Box<
                    dyn FnOnce() -> Result<ScrollbackSnapshot, SnapshotError> + Send + 'static,
                > = Box::new(move || handle.export_scrollback(history_lines));
                job
            })
            .collect();
    let results = run_bounded_exports(jobs, timeout);

    let mut blobs: Vec<Vec<Vec<Option<ScrollbackBlob>>>> = leaf_counts
        .iter()
        .map(|tabs| {
            tabs.iter()
                .map(|&leaves| (0..leaves).map(|_| None).collect())
                .collect()
        })
        .collect();
    let mut budget = ScrollbackEncodeBudget::new();
    let mut summary = ExportSummary::default();
    for (target, result) in targets.into_iter().zip(results.into_iter()) {
        let Some(result) = result else {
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
        match ScrollbackBlob::encode(&exported, &mut budget) {
            Ok(blob) => {
                eprintln!(
                    "[session] pane={} scrollback: history={} visible={} truncated={} bytes={}",
                    target.pane_id,
                    exported.history.len(),
                    exported.visible.len(),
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
    use std::sync::mpsc;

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
}
