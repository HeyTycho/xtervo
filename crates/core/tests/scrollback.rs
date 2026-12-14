// SPDX-License-Identifier: GPL-3.0-only
//! 快照导出/恢复的 actor 级集成测试（不启动 PTY/UI）。
//!
//! 纯 `Term` 的单元测试在 `src/scrollback.rs`；这里验证 `PaneHandle` 控制面
//! 真的把快照送进 actor、恢复后能继续接受新输出，以及非空 Term 不会被覆盖。

use std::io::Write;
use std::thread;
use std::time::{Duration, Instant};

use xtervo_core::transport::SocketPairTransport;
use xtervo_core::{
    spawn_with_transport, Backend, CellSnapshot, CursorSnapshot, LineSnapshot, PaneConfig,
    RestoreError, ScrollbackSnapshot, SnapshotError, SNAPSHOT_VERSION,
};

const COLS: usize = 20;
const ROWS: usize = 4;

fn line(text: &str) -> LineSnapshot {
    let mut cells = vec![CellSnapshot::default(); COLS];
    for (index, ch) in text.chars().take(COLS).enumerate() {
        cells[index].ch = ch;
    }
    LineSnapshot {
        cells,
        zerowidth: Vec::new(),
    }
}

fn snapshot() -> ScrollbackSnapshot {
    ScrollbackSnapshot {
        version: SNAPSHOT_VERSION,
        cols: COLS as u16,
        rows: ROWS as u16,
        history_limit: 10,
        truncated_history: 0,
        history: vec![line("history")],
        visible: vec![line("restored"), line("second"), line(""), line("")],
        cursor: CursorSnapshot {
            row: 1,
            col: 6,
            pending_wrap: false,
        },
    }
}

fn frame_text(frame: &xtervo_core::Frame, row: usize) -> String {
    let mut text: String = (0..COLS)
        .map(|col| frame.cells[row * COLS + col].char())
        .collect();
    while text.ends_with(' ') {
        text.pop();
    }
    text
}

#[test]
fn actor_restore_then_export_and_new_output() {
    let (transport, mut plugin) = SocketPairTransport::pair().expect("socketpair");
    let config = PaneConfig {
        cols: COLS as u16,
        rows: ROWS as u16,
        scrollback: 32,
        ..PaneConfig::default()
    };
    let handle = spawn_with_transport(config, Backend::Plugin(Box::new(transport)))
        .expect("spawn plugin pane");

    let report = handle
        .restore_scrollback(snapshot())
        .expect("restore into fresh pane");
    assert_eq!(report.history_lines, 1);
    assert_eq!(report.visible_lines, ROWS);
    assert_eq!(report.dropped_history, 0);

    // 导出应看到刚恢复的历史 + 可见屏。
    let exported = handle.export_scrollback(10).expect("export after restore");
    assert_eq!(exported.history.len(), 1);
    assert_eq!(exported.visible[0].cells[0].ch, 'r');
    assert_eq!(exported.cursor.col, 6);

    // 恢复后继续喂真实输出：光标应在 "second" 末尾，而不是回到 (0,0)。
    plugin.write_all(b"X").expect("write plugin output");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut frame = handle.pull(handle.new_frame());
    loop {
        if frame.cells[1 * COLS + 6].char() == 'X' {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "actor 未在超时内处理恢复后的新输出: row0={:?} row1={:?}",
            frame_text(&frame, 0),
            frame_text(&frame, 1)
        );
        thread::sleep(Duration::from_millis(10));
        frame = handle.pull(handle.new_frame());
    }
    assert_eq!(frame_text(&frame, 0), "restored");
    assert_eq!(frame_text(&frame, 1), "secondX");

    // 非空 Term 再次恢复必须被拒绝且不覆盖内容。
    let error = handle
        .restore_scrollback(snapshot())
        .expect_err("non-empty pane must reject restore");
    assert_eq!(error, RestoreError::TermNotEmpty);
    let after = handle
        .export_scrollback(10)
        .expect("export after rejection");
    assert_eq!(after.visible[1].cells[6].ch, 'X');
    assert_eq!(after.visible[0].cells[0].ch, 'r');
}

/// 会话 v3 的顺序契约：快照在读取线程启动前恢复；随后 shell/transport 立刻
/// 输出 100 行也只能追加在恢复内容之后，不能覆盖或抢在 preload 前面。
#[test]
fn preload_then_immediate_100_lines_keeps_history_below_new_output() {
    let (transport, mut plugin) = SocketPairTransport::pair().expect("socketpair");
    let config = PaneConfig {
        cols: COLS as u16,
        rows: ROWS as u16,
        scrollback: 512,
        ..PaneConfig::default()
    };
    let handle = xtervo_core::spawn_with_transport_and_scrollback(
        config,
        Backend::Plugin(Box::new(transport)),
        snapshot(),
    )
    .expect("spawn preloaded plugin pane");

    // spawn 返回时恢复已完成；立刻灌 100 行真实输出。
    plugin.write_all(b"\r\n").expect("newline");
    for index in 0..100 {
        plugin
            .write_all(format!("live-{index}\r\n").as_bytes())
            .expect("write live line");
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let exported = loop {
        let exported = handle.export_scrollback(500).expect("export");
        let all: Vec<String> = exported
            .history
            .iter()
            .chain(exported.visible.iter())
            .map(|line| {
                line.cells
                    .iter()
                    .map(|cell| cell.ch)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        if all.iter().any(|line| line == "live-99") {
            break all;
        }
        assert!(
            Instant::now() < deadline,
            "100 行输出未在超时内到达: {all:?}"
        );
        thread::sleep(Duration::from_millis(10));
    };

    let position = |needle: &str| exported.iter().position(|line| line.trim_end() == needle);
    // preload 的 history/visible 在 live-0 之上；新输出只追加，不覆盖。
    let history = position("history").expect("preload history still present");
    let restored = position("restored").expect("preload visible still present");
    let first_live = position("live-0").expect("first live line");
    let last_live = position("live-99").expect("last live line");
    assert!(
        history < restored,
        "history 应在 visible 之上: {exported:?}"
    );
    assert!(
        restored < first_live,
        "preload 必须在 live 输出之前: {exported:?}"
    );
    assert!(first_live < last_live);
    // 最后一行后面只会跟着未写满的可见屏空行，不应再有其它内容。
    assert!(
        exported.len() - last_live <= ROWS,
        "最新一行应在底部可见屏内: {exported:?}"
    );
}

/// restore 失败（尺寸不符/版本不符）不能阻止 pane 启动：回退空屏，真实输出
/// 正常进入 Term。
#[test]
fn preload_failure_falls_back_to_empty_pane_and_keeps_working() {
    for broken in [
        ScrollbackSnapshot {
            cols: COLS as u16 + 1,
            ..snapshot()
        },
        ScrollbackSnapshot {
            version: 0,
            ..snapshot()
        },
    ] {
        let (transport, mut plugin) = SocketPairTransport::pair().expect("socketpair");
        let config = PaneConfig {
            cols: COLS as u16,
            rows: ROWS as u16,
            scrollback: 32,
            ..PaneConfig::default()
        };
        let handle = xtervo_core::spawn_with_transport_and_scrollback(
            config,
            Backend::Plugin(Box::new(transport)),
            broken,
        )
        .expect("pane must still spawn when restore fails");

        plugin.write_all(b"fallback-ok").expect("write output");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut frame = handle.pull(handle.new_frame());
        loop {
            if frame_text(&frame, 0).starts_with("fallback-ok") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "restore 失败后 pane 未接受真实输出: row0={:?}",
                frame_text(&frame, 0)
            );
            thread::sleep(Duration::from_millis(10));
            frame = handle.pull(handle.new_frame());
        }
        // 失败的 preload 不应留下任何恢复内容。
        assert_ne!(frame_text(&frame, 0), "restored");
        assert_ne!(frame_text(&frame, 1), "second");
    }
}

/// 后台捕获按旧几何计划预算，但 actor 在导出前 pane 变宽/变高：
/// `export_scrollback_with_cells` 必须按 actor 当前实际尺寸裁剪历史，
/// 任何情况下快照 cell 数都不能超过请求的 `max_cells`。
#[test]
fn export_with_cells_caps_history_to_widened_actor_dimensions() {
    let (transport, mut plugin) = SocketPairTransport::pair().expect("socketpair");
    let config = PaneConfig {
        cols: COLS as u16,
        rows: ROWS as u16,
        scrollback: 256,
        ..PaneConfig::default()
    };
    let mut handle =
        spawn_with_transport(config, Backend::Plugin(Box::new(transport))).expect("spawn pane");

    for index in 0..40 {
        plugin
            .write_all(format!("line-{index}\r\n").as_bytes())
            .expect("write plugin output");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let exported = handle.export_scrollback(500).expect("export while feeding");
        let all: Vec<String> = exported
            .history
            .iter()
            .chain(exported.visible.iter())
            .map(|line| {
                line.cells
                    .iter()
                    .map(|cell| cell.ch)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        if all.iter().any(|line| line.contains("line-39")) {
            break;
        }
        assert!(Instant::now() < deadline, "line-39 未到达: {all:?}");
        thread::sleep(Duration::from_millis(10));
    }

    // 20x4 -> 30x6：实际可见屏 180 cells，远超计划时可见屏 80 cells。
    handle.resize(30, 6);
    // 控制通道 FIFO：后续导出在 resize 之后处理，看到的是 30x6。
    let error = handle
        .export_scrollback_with_cells(100, 179)
        .expect_err("visible screen alone exceeds budget");
    assert_eq!(
        error,
        SnapshotError::CellBudgetExceeded {
            limit: 179,
            required: 180
        }
    );

    // 预算 240：可见屏 180 + 最多 2 行历史（2*30=60）。
    let exported = handle
        .export_scrollback_with_cells(100, 240)
        .expect("widen capture within budget");
    assert_eq!((exported.cols, exported.rows), (30, 6));
    assert_eq!(exported.history_limit, 2);
    assert_eq!(exported.history.len(), 2);
    assert_eq!(exported.visible.len(), 6);
    let cells = (exported.history.len() + exported.visible.len()) * exported.cols as usize;
    assert!(cells <= 240, "captured cells {cells} exceeded budget 240");

    // 旧 API 仍可用，且 actor 尺寸已经更新。
    let legacy = handle.export_scrollback(100).expect("legacy export");
    assert_eq!((legacy.cols, legacy.rows), (30, 6));
}
