// SPDX-License-Identifier: GPL-3.0-only
//! 有界周期 scrollback autosave 的写盘协调与后台 worker。
//!
//! 设计要点：
//! - UI 线程只在 2s 布局 autosave 的节拍里按间隔启动后台捕获（默认 15s），
//!   不在 UI 线程等待任何 pane actor；
//! - 同一时刻最多一轮捕获/写盘（[`SessionWriteCoordinator`] 的原子 flag），
//!   上一轮未结束时直接跳过，避免慢盘/慢 actor 导致任务堆积；
//! - 所有 session 写盘（2s 布局 autosave、后台 scrollback、退出/重启最终保存）
//!   都经过同一个写锁；后台快照在写入前校验 generation，若期间已有更新的布局
//!   写盘则丢弃过期快照，绝不把较旧布局盖回磁盘；
//! - 导出/编码沿用 [`crate::scrollback_capture::fill_snapshot_scrollbacks`] 的
//!   会话 cell 预算、单 leaf 512KiB/8MiB、会话文件 32MiB 与有界等待语义，
//!   写盘沿用 [`crate::session::save_v2_to`] 的临时文件 + fsync + rename + `.bak`；
//! - 任何保存失败（ENOSPC/权限）只记录可读错误，不 panic、不紧循环重试，旧
//!   session/.bak 保持原样。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use crate::scrollback_capture::EXPORT_WAIT_BUDGET;
use crate::scrollback_capture::{fill_snapshot_scrollbacks, WindowExportHandles};
use crate::session::{self, SnapshotV2};

/// 周期 scrollback autosave 的默认间隔（从一轮启动到下一轮最早启动时间）。
///
/// 捕获本身有界（actor 导出整批最多 [`EXPORT_WAIT_BUDGET`]），慢盘/慢编码也只会
/// 让上一轮继续占用捕获槽，下一轮按“跳过仍在运行”处理，不会并发堆积。
pub const SCROLLBACK_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(15);

/// 日志/原因标识。
pub const SCROLLBACK_AUTOSAVE_REASON: &str = "autosave-scrollback";

/// 进程内 session 写盘/捕获协调器。
///
/// UI 线程和后台 worker 都持有同一个 `Arc`：UI 侧只做无磁盘等待的 generation
/// 更新/try-lock，后台侧在写盘前检查 generation。锁内部没有 I/O，只有
/// [`commit_scrollback_snapshot_to`]/[`commit_snapshot_forced`] 在持锁期间写盘。
pub struct SessionWriteCoordinator {
    write_gate: Mutex<()>,
    generation: AtomicU64,
    scrollback_capture_running: AtomicBool,
}

impl Default for SessionWriteCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionWriteCoordinator {
    pub fn new() -> Self {
        Self {
            write_gate: Mutex::new(()),
            generation: AtomicU64::new(0),
            scrollback_capture_running: AtomicBool::new(false),
        }
    }

    /// 当前布局/写盘代次。后台捕获启动时记录，写入前必须仍相等。
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// 标记有更新的布局/最终保存代次，使旧的在途 scrollback 快照失效。
    pub fn bump_generation(&self) -> u64 {
        self.generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1)
    }

    /// 阻塞获取写锁（退出/重启等最终保存用；调用方不在 UI 高频路径）。
    pub fn lock_writes(&self) -> MutexGuard<'_, ()> {
        self.write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 非阻塞尝试写锁（2s 布局 autosave 用：后台写盘时不阻塞 UI，下一拍重试）。
    pub fn try_lock_writes(&self) -> Option<MutexGuard<'_, ()>> {
        match self.write_gate.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// 上一轮后台 scrollback 捕获/保存是否仍在进行（单测/诊断）。
    #[cfg(test)]
    pub fn scrollback_capture_running(&self) -> bool {
        self.scrollback_capture_running.load(Ordering::SeqCst)
    }

    /// 取得本轮 scrollback 捕获许可；已有捕获在跑时返回 `None`（跳过本轮）。
    ///
    /// 许可被 drop（正常结束、保存失败或线程 panic 展开）时自动释放捕获槽。
    pub fn try_begin_scrollback_capture(self: &Arc<Self>) -> Option<ScrollbackCapturePermit> {
        if self
            .scrollback_capture_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        Some(ScrollbackCapturePermit {
            coordinator: Arc::clone(self),
        })
    }
}

/// 一轮后台 scrollback 捕获/保存的 RAII 许可；drop 即释放“正在捕获”槽位。
pub struct ScrollbackCapturePermit {
    coordinator: Arc<SessionWriteCoordinator>,
}

impl Drop for ScrollbackCapturePermit {
    fn drop(&mut self) {
        self.coordinator
            .scrollback_capture_running
            .store(false, Ordering::SeqCst);
    }
}

/// 后台 scrollback autosave 的提交结果（日志/单测用）。
#[derive(Debug)]
pub enum ScrollbackAutosaveCommit {
    Saved(PathBuf),
    Stale { expected: u64, current: u64 },
    Failed { path: PathBuf, error: io::Error },
}

impl ScrollbackAutosaveCommit {
    #[cfg(test)]
    pub fn is_saved(&self) -> bool {
        matches!(self, Self::Saved(_))
    }

    #[cfg(test)]
    pub fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }
}

/// 后台快照写盘：仅在 generation 未变时原子保存，成功后推进 generation。
///
/// 检查 generation 与 `save_v2_to` 在同一写锁内完成，因此：
/// - 若期间布局 autosave 已写出更新的布局（bump generation），这里直接丢弃；
/// - 若后台先拿到锁并写入，随后布局 autosave 会覆盖为更新布局；
/// - 最终 exit/restart 保存走 [`commit_snapshot_forced`] 并在进入前 bump
///   generation，保证旧后台快照绝不会在最终保存之后落盘。
pub fn commit_scrollback_snapshot_to(
    coordinator: &Arc<SessionWriteCoordinator>,
    expected_generation: u64,
    snapshot: &SnapshotV2,
    path: &Path,
) -> ScrollbackAutosaveCommit {
    let _guard = coordinator.lock_writes();
    let current = coordinator.generation();
    if current != expected_generation {
        return ScrollbackAutosaveCommit::Stale {
            expected: expected_generation,
            current,
        };
    }
    match session::save_v2_to(path, snapshot) {
        Ok(()) => {
            coordinator.bump_generation();
            ScrollbackAutosaveCommit::Saved(path.to_path_buf())
        }
        Err(error) => ScrollbackAutosaveCommit::Failed {
            path: path.to_path_buf(),
            error,
        },
    }
}

/// 最终保存（手工/退出/恢复后消费快照）：忽略 generation，覆盖为当前最新快照。
///
/// 调用方仍应先 bump generation 作废旧后台快照；写锁保证若旧快照正在写盘，
/// 本次会等它完成后覆盖，最终落盘的一定是最新快照。
pub fn commit_snapshot_forced(
    coordinator: &Arc<SessionWriteCoordinator>,
    snapshot: &SnapshotV2,
    path: &Path,
) -> io::Result<PathBuf> {
    let _guard = coordinator.lock_writes();
    session::save_v2_to(path, snapshot)?;
    coordinator.bump_generation();
    Ok(path.to_path_buf())
}

/// 启动后台 scrollback autosave worker。
///
/// 调用方必须先在 UI 线程完成轻量布局/handle 收集并用
/// [`SessionWriteCoordinator::try_begin_scrollback_capture`] 取得 `permit`；
/// 本函数只 spawn 线程并立即返回。导出、编码、写盘都在后台线程，整批等待受
/// [`EXPORT_WAIT_BUDGET`] 约束；写盘失败只记录日志并释放许可。
#[allow(clippy::too_many_arguments)]
pub fn spawn_scrollback_autosave(
    permit: ScrollbackCapturePermit,
    coordinator: Arc<SessionWriteCoordinator>,
    expected_generation: u64,
    mut snapshot: SnapshotV2,
    export_handles: Vec<WindowExportHandles>,
    history_lines: usize,
    path: PathBuf,
) -> io::Result<std::thread::JoinHandle<()>> {
    let window_count = snapshot.windows.len();
    let tab_count: usize = snapshot
        .windows
        .iter()
        .map(|window| window.tabs.len())
        .sum();
    std::thread::Builder::new()
        .name("session-scrollback-autosave".into())
        .spawn(move || {
            // 许可持有到导出+写盘彻底结束（含失败/展开），期间调度器不会重复起任务。
            let _permit = permit;
            let summary = fill_snapshot_scrollbacks(
                &mut snapshot,
                &export_handles,
                history_lines,
                EXPORT_WAIT_BUDGET,
            );
            eprintln!(
                "[session] {SCROLLBACK_AUTOSAVE_REASON}: 捕获完成 windows={window_count} tabs={tab_count} exported={} dropped={} timed_out={} lines={history_lines}",
                summary.exported, summary.dropped, summary.timed_out
            );
            match commit_scrollback_snapshot_to(
                &coordinator,
                expected_generation,
                &snapshot,
                &path,
            ) {
                ScrollbackAutosaveCommit::Saved(saved) => {
                    eprintln!(
                        "[session] {SCROLLBACK_AUTOSAVE_REASON}: 已保存 {}（{} 个窗口 / {} 个标签，generation={expected_generation}）",
                        saved.display(),
                        window_count,
                        tab_count
                    );
                }
                ScrollbackAutosaveCommit::Stale { expected, current } => {
                    eprintln!(
                        "[session] {SCROLLBACK_AUTOSAVE_REASON}: 丢弃过期快照（generation {expected} != 当前 {current}），避免覆盖较新布局"
                    );
                }
                ScrollbackAutosaveCommit::Failed { path, error } => {
                    eprintln!(
                        "[session] {SCROLLBACK_AUTOSAVE_REASON}: 保存失败，旧快照与 .bak 保持不变: {}: {error}",
                        path.display()
                    );
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        ScrollbackBlob, ScrollbackDecodeBudget, ScrollbackEncodeBudget, TabSnapshot, Tree,
        WindowGeometry, WindowSnapshot, MAX_SCROLLBACK_CELLS_PER_SESSION,
    };
    use xtervo_core::{CellSnapshot, CursorSnapshot, LineSnapshot, ScrollbackSnapshot};

    fn fake_scrollback(cols: u16, rows: u16, history: usize, marker: char) -> ScrollbackSnapshot {
        let line = |ch: char| LineSnapshot {
            cells: (0..cols)
                .map(|_| CellSnapshot {
                    ch,
                    ..CellSnapshot::default()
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
            history: (0..history).map(|_| line('h')).collect(),
            visible: (0..rows)
                .map(|index| line(if index == 0 { marker } else { 'v' }))
                .collect(),
            cursor: CursorSnapshot {
                row: 0,
                col: 0,
                pending_wrap: false,
            },
        }
    }

    fn snapshot_with_tab(title: &str, blob: Option<ScrollbackBlob>) -> SnapshotV2 {
        SnapshotV2::new(vec![WindowSnapshot {
            id: 1,
            geometry: WindowGeometry::UNKNOWN,
            maximized: false,
            active_tab: 0,
            tabs: vec![TabSnapshot {
                title: title.to_string(),
                focused: 0,
                pinned: false,
                title_locked: false,
                tree: Tree::Leaf {
                    cwd: Some("/tmp".into()),
                    profile_id: None,
                    scrollback: blob,
                },
            }],
        }])
    }

    #[test]
    fn capture_permit_suppresses_overlap_and_releases_on_drop() {
        let coordinator = Arc::new(SessionWriteCoordinator::new());
        let first = coordinator
            .try_begin_scrollback_capture()
            .expect("first capture permitted");
        assert!(coordinator.scrollback_capture_running());
        assert!(
            coordinator.try_begin_scrollback_capture().is_none(),
            "overlapping capture must be skipped"
        );
        drop(first);
        assert!(!coordinator.scrollback_capture_running());
        let second = coordinator
            .try_begin_scrollback_capture()
            .expect("slot released after drop");
        drop(second);
    }

    #[test]
    fn stale_scrollback_commit_cannot_overwrite_newer_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let coordinator = Arc::new(SessionWriteCoordinator::new());
        let stale_generation = coordinator.generation();
        let stale = snapshot_with_tab("old-layout", None);
        let newer_layout = snapshot_with_tab("new-layout", None);

        // 模拟 layout autosave 写出更新布局并推进 generation。
        coordinator.bump_generation();
        {
            let _guard = coordinator.lock_writes();
            session::save_v2_to(&path, &newer_layout).unwrap();
        }

        let outcome = commit_scrollback_snapshot_to(&coordinator, stale_generation, &stale, &path);
        assert!(
            outcome.is_stale(),
            "stale snapshot must be rejected: {outcome:?}"
        );
        assert_eq!(session::load_v2_from(&path), Some(newer_layout));
    }

    #[test]
    fn worker_saves_v3_snapshot_and_releases_capture_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let coordinator = Arc::new(SessionWriteCoordinator::new());
        let generation = coordinator.generation();
        let snapshot = snapshot_with_tab("worker", None);
        let handles = vec![WindowExportHandles {
            window_id: 1,
            tabs: vec![vec![None]],
        }];
        let permit = coordinator.try_begin_scrollback_capture().unwrap();
        let join = spawn_scrollback_autosave(
            permit,
            Arc::clone(&coordinator),
            generation,
            snapshot.clone(),
            handles,
            500,
            path.clone(),
        )
        .unwrap();
        join.join().unwrap();
        assert!(session::load_v2_from(&path).is_some());
        assert_eq!(session::load_v2_from(&path), Some(snapshot));
        assert!(
            !coordinator.scrollback_capture_running(),
            "worker completion must release the capture slot"
        );
    }

    #[test]
    fn autosave_commit_roundtrips_budget_clipped_scrollback_and_bak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let coordinator = Arc::new(SessionWriteCoordinator::new());

        // 可见屏 8x2=16 cells；预算 40 cells -> 历史最多 (40-16)/8 = 3 行。
        let mut encode_budget = ScrollbackEncodeBudget::with_limit_cells(40);
        let raw = fake_scrollback(8, 2, 50, 'A');
        let blob = ScrollbackBlob::encode(&raw, &mut encode_budget).unwrap();
        assert_eq!(blob.codec, session::SCROLLBACK_CODEC);
        assert!(blob.truncated_history, "旧历史应被会话 cell 预算裁掉");
        let snapshot1 = snapshot_with_tab("first", Some(blob));

        let gen = coordinator.generation();
        let outcome = commit_scrollback_snapshot_to(&coordinator, gen, &snapshot1, &path);
        assert!(outcome.is_saved(), "{outcome:?}");
        let loaded = session::load_v2_from(&path).unwrap();
        assert_eq!(loaded.version, session::VERSION);
        let stored = loaded.windows[0].tabs[0].tree.leaf_scrollbacks()[0]
            .clone()
            .expect("scrollback blob persisted");
        assert_eq!(stored.codec, "gzip+base64");
        let decoded = stored.decode(&mut ScrollbackDecodeBudget::new()).unwrap();
        assert_eq!(decoded.history.len(), 3);
        assert_eq!(decoded.visible.len(), 2);
        assert_eq!(
            decoded.visible[0].cells[0].ch, 'A',
            "visible screen must be preserved"
        );
        let cells = (decoded.history.len() + decoded.visible.len()) * decoded.cols as usize;
        assert!(
            cells <= 40,
            "decoded cells {cells} exceeded encode budget 40"
        );

        // 再写一份：上一代 .bak 应保留含可解码 scrollback 的 v3 快照。
        let mut encode_budget2 =
            ScrollbackEncodeBudget::with_limit_cells(MAX_SCROLLBACK_CELLS_PER_SESSION);
        let blob2 =
            ScrollbackBlob::encode(&fake_scrollback(8, 2, 4, 'B'), &mut encode_budget2).unwrap();
        let snapshot2 = snapshot_with_tab("second", Some(blob2));
        let gen2 = coordinator.generation();
        assert!(commit_scrollback_snapshot_to(&coordinator, gen2, &snapshot2, &path).is_saved());
        assert_eq!(session::load_v2_from(&path), Some(snapshot2));
        // 损坏主文件 -> 回退上一代 .bak（仍带 v3 scrollback）。
        std::fs::write(&path, b"{broken").unwrap();
        let recovered = session::load_v2_from(&path).expect("fallback to .bak");
        assert_eq!(recovered, snapshot1);
        let recovered_blob = recovered.windows[0].tabs[0].tree.leaf_scrollbacks()[0]
            .clone()
            .expect("bak scrollback");
        assert!(recovered_blob
            .decode(&mut ScrollbackDecodeBudget::new())
            .is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn failed_autosave_keeps_existing_session_and_bak_intact() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let coordinator = Arc::new(SessionWriteCoordinator::new());
        let first = snapshot_with_tab("first", None);
        let second = snapshot_with_tab("second", None);
        session::save_v2_to(&path, &first).unwrap();
        session::save_v2_to(&path, &second).unwrap();
        let before_main = std::fs::read(&path).unwrap();
        let backup = path.with_extension("json.bak");
        let before_bak = std::fs::read(&backup).unwrap();
        assert_eq!(session::load_v2_from(&backup), Some(first));

        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let third = snapshot_with_tab("third", None);
        let gen = coordinator.generation();
        let outcome = commit_scrollback_snapshot_to(&coordinator, gen, &third, &path);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        match outcome {
            ScrollbackAutosaveCommit::Failed { error, .. } => {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
                assert!(
                    error.to_string().contains("session.json"),
                    "error should include path context: {error}"
                );
            }
            other => panic!("expected permission failure, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before_main,
            "主快照必须原样保留"
        );
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            before_bak,
            ".bak 必须原样保留"
        );
        assert_eq!(session::load_v2_from(&path), Some(second));
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(coordinator.generation(), gen, "失败不应推进 generation");
    }

    #[test]
    fn save_failure_when_target_is_directory_is_reported_not_panicked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::create_dir(&path).unwrap();
        let coordinator = Arc::new(SessionWriteCoordinator::new());
        let snapshot = snapshot_with_tab("target-dir", None);
        let gen = coordinator.generation();
        let outcome = commit_scrollback_snapshot_to(&coordinator, gen, &snapshot, &path);
        assert!(
            matches!(outcome, ScrollbackAutosaveCommit::Failed { .. }),
            "{outcome:?}"
        );
        assert!(
            path.is_dir(),
            "existing target directory must remain untouched"
        );
    }
}
