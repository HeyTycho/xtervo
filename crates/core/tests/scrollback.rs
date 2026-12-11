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
    RestoreError, ScrollbackSnapshot, SNAPSHOT_VERSION,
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
