# 滚动历史/屏幕恢复：session v3 接线方案

状态：**session v3 codec + 退出/手动捕获/恢复已接线**（autosave 仍是布局-only）。
core 的 snapshot/restore API 在 `6188614` 落地；v3 实现见
`crates/app/src/session.rs`（codec/预算/v2 兼容/文件权限）与
`crates/app/src/scrollback_capture.rs` + `main.rs`（后台分片有界捕获、按 leaf
矩形恢复、HiDPI scale 换算）。已覆盖 Xvfb 常规 + 2× HiDPI e2e；剩余验收：
opt-in 的 15m 内存 soak（由 lead 跑门禁）。

实现偏差（相对下文设计）：没有引入 `new_empty/start` 两阶段公开 API；PTY/插件
后端可以先建立，但**读线程在 `restore_scrollback` 之后才启动**，真实输出只会
停在 PTY/socket 缓冲里，因此同样满足“恢复先于任何 feed”。恢复时按布局树算出
每个 leaf 的矩形创建 Term（否则拆分 pane 会因尺寸不符丢历史）。

## 1. 目标与非目标

目标：

- 重启/恢复会话后，pane 的可见屏 + 有界 scrollback 仍在，能向上滚回。
- 只在**本地 shell / SSH / serial / telnet 的 PaneHandle 层**做，不恢复进程。
- 旧 v2 快照继续可读；v3 只 additive；损坏的单个 pane 历史被丢弃，不拖垮整份布局。
- 恢复期间真实输出不得覆盖/穿插在 preload 之前；恢复完成后自动回到底部。

非目标：

- 不恢复备用屏、running TUI 状态、图片/Sixel placement、OSC 8 链接位置。
- 不恢复光标形状/滚动区/SGR 模板/调色板覆盖；这些由后续真实输出重建。
- 不把 scrollback 当“会话崩溃恢复”；子进程不保活。

## 2. 现有 core API（已完成）

`crates/core/src/scrollback.rs`：

```rust
capture_scrollback(&Term, history_limit) -> ScrollbackSnapshot
capture_scrollback_with_cells(&Term, history_limit, max_cells) -> Result<ScrollbackSnapshot, SnapshotError>
restore_scrollback(&mut Term, &ScrollbackSnapshot) -> Result<RestoreReport, RestoreError>
PaneHandle::export_scrollback(history_limit) -> Result<ScrollbackSnapshot, SnapshotError>
PaneHandle::export_scrollback_with_cells(history_limit, max_cells) -> Result<ScrollbackSnapshot, SnapshotError>
ScrollbackExportHandle::export_scrollback_with_cells_timeout(history_limit, max_cells, timeout) -> Result<ScrollbackSnapshot, SnapshotError>
PaneHandle::restore_scrollback(ScrollbackSnapshot) -> Result<RestoreReport, RestoreError>
```

约束：`restore_scrollback` 只接受**空 Term**（版本/尺寸/无历史/光标原点/无选区），
否则 `TermNotEmpty` 且不修改；导出含 visible + 最新 history，cell 上限
`MAX_SNAPSHOT_CELLS=2_000_000`，历史行上限 10k。`*_with_cells` 按 Term 当前
实际 cols/rows 与请求的 `max_cells` 严格裁剪历史；连可见屏都放不下时返回
`CellBudgetExceeded` 而不分配快照。

## 3. session v3 schema

```jsonc
{
  "version": 3,
  "windows": [{
    "id": 1, "geometry": {...}, "maximized": false, "active_tab": 0,
    "tabs": [{
      "title": "...", "focused": 0, "pinned": false, "title_locked": false,
      "tree": {
        "kind": "leaf",
        "cwd": "/home/...",
        "profile_id": 3,
        "scrollback": {
          "codec": "gzip+base64",
          "cols": 120, "rows": 32,
          "truncated_history": false,
          "data": "H4sI..."       // gzip(JSON(ScrollbackSnapshot))
        }
      }
    }]
  }]
}
```

- `scrollback` 是 **additive**；v2 读入时缺省 `None`，v3 写盘时仍可省略。
- 每个 leaf 最多 1 份；树结构不变，不新增并行数组，避免 leaf 顺序漂移。
- 编码先用 `serde_json` 序列化 core snapshot，再 gzip，再 base64（session 是 JSON）。
  `flate2` 已在依赖图中；若不想新增直接依赖，可换手写 RLE，但 gzip 更简单、可测。
- 解码上限：压缩后 ≤ 512 KiB/leaf、解压后 ≤ 8 MiB/leaf、总解压 ≤ 32 MiB/session
  （一份共享预算跨所有窗口/标签/leaf，先查余额再解压，不先解压 8 MiB+1）；
  session.json / `.bak` 文件 ≤ 32 MiB（metadata + 有界读取，先拒超大文件再解析）；
  超限丢弃该 leaf 历史并记日志，不拒绝布局。
- leaf 容错：磁盘 JSON 的 `scrollback` 字段先按 raw value 收下再单独解析，
  缺失/类型错误/缺字段只丢该 leaf 历史并记警告；外层健康窗口/布局仍加载；
  顶层未知/未来版本仍按损坏拒绝并走 `.bak` 回退。
- 写盘前裁剪：默认每 pane 最多 500 行历史（可配 0..=2000），总 cell 预算
  1,000,000（约 16 MiB 解压前）；超出时丢最旧前缀、保留最新后缀（紧邻可见屏），
  visible 屏始终保留；预算连 visible 都放不下时 encode 明确失败，不在余额置零后
  继续写后续 pane。
- 捕获路径：手动 Restart Session 在 UI 线程只收布局 + 可跨线程 leaf 导出句柄，
  actor 导出按 leaf 逐个进行，整批最多等 2s，每个非末尾 leaf 只占一段有界切片
  （按剩余 leaf 均分且不超 500ms）；每次发请求前按剩余 leaf 从会话 cell 预算
  预留有界额度作为 `max_cells`，成功编码只按实际消耗扣账并退回未用部分，超时/
  失败保守保留预留（旧 actor 可能仍在按该额度构造快照），actor 再按当前实际
  网格尺寸裁剪，因此所有在途/迟到未编码快照与已编码 cell 合计不超会话预算；
  JSON/gzip/base64 编码与写盘在后台线程；clean-exit 走同一套有界捕获，仍会
  写出 scrollback。
- 几何：快照保存窗口物理像素 + additive `scale_factor`（旧快照缺省 1.0），恢复
  内容区/网格按 `physical / scale_factor` 换算成逻辑像素，2× HiDPI 同显示器恢复
  不会因网格翻倍丢历史。
- 权限：Unix 上临时文件、主文件（rename 自临时文件）与 `.bak` 均从创建起 0600，
  不依赖 umask；已存在目录权限不变。
- `version=4` 等未知版本仍按现有损坏/未来版本保护处理（只读，不覆盖）。

## 4. PTY 启动顺序（关键）

现状：`create_pane` 立即 spawn 子进程；PTY 输出和 shell prompt 可能在 restore
前进入 Term，导致 `TermNotEmpty`。不能靠“spawn 后 sleep”解决。

方案：把 pane 创建拆成两阶段，actor 增加显式 `Start`：

1. `PaneHandle::new_empty(opts)`：只创建 Term/actor/帧资源，**不 spawn 子进程**，
   `force_full=true`。
2. 恢复端在空 Term 上调用 `restore_scrollback`；失败/无历史则跳过。
3. `PaneHandle::start(cmd, env, cwd)`：spawn PTY，后续输出正常 feed。
4. 非恢复路径在 `new_empty` 后立即 `start`（封装 `create_pane` 保持旧行为）。

actor 在 `Start` 之前只接受 Preload/Resize/Export/Shutdown；任何 PTY 输出都不会
早于 preload。SSH/serial/telnet 的后端连接同样在 `Start` 之后建立；它们的
连接输出不会与 preload 竞争。

必须补的测试：

- fake backend：`new_empty` → restore → `start`，start 后立即 emit 100 行；
  preload 内容仍在最底部之前，未被覆盖。
- `start` 前 emit 被拒绝/排队，不能写入 Term。
- restore 失败（TermNotEmpty/尺寸不符）→ 仍能 start，pane 可用，历史丢弃有日志。
- 旧路径 `create_pane` 行为不变（现有测试全跑）。

## 5. capture / restore 接线点

- capture：`capture_tabs_snapshot`/autosave 只读布局；退出/手动保存才导出
  scrollback。手动 Restart Session 在 UI 线程只收布局 + 每个 leaf 的可跨线程
  `ScrollbackExportHandle`，后台 worker 逐个执行 actor 导出（每个慢 pane 只占
  有界等待切片、整批最多等 2s，超时/失败 leaf 只丢自己历史，后续健康 pane 仍会
  收到请求）、JSON/gzip/base64 编码与写盘；每次请求前按剩余 leaf 从会话 cell
  预算预留有界 `max_cells`，成功编码按实际消耗结清并退回未用部分，超时/失败
  保守保留预留（旧 actor 可能仍在捕获），pane 在计划后变宽也按 actor 当前实际
  尺寸裁剪，所有在途/迟到快照与已编码 cell 合计在会话 cell 预算内；clean-exit
  走同一套有界捕获。autosave 仍只存布局；异常崩溃可能没有最新 scrollback。
- restore：`restore_window_snapshot` 建 tab 时把 leaf 的 scrollback 传给
  `create_pane_with_scrollback`；先 restore 再 start；失败回退普通 shell。
- UI：恢复后 `refresh_views`/`redraw_visible`，光标/滚动条回底部；`force_full` 已在 core 设置。

## 6. 配置与隐私

终端输出可能含 token、密码、私钥。建议默认 **opt-in**：

```toml
restore_scrollback = false          # 默认关闭
restore_scrollback_lines = 500      # 0..=2000
```

- 设置页放在 Terminal / Behavior 或 Labs，文案明确“会把终端文本写入 session 文件”。
- 关闭时 v3 不写 `scrollback`，保持旧体积/隐私。
- `.bak` 轮转同样含历史；文档说明磁盘上未加密，建议磁盘加密。
- Vault 凭据不进入 scrollback 的特殊处理不在首版；靠用户 opt-in/清理历史。

## 7. 验收

1. core：已有 390 tests 中的 scrollback 10 单测 + actor 集成测试。
2. session：v2→v3 additive roundtrip；压缩损坏/超限丢弃单 pane；总预算；旧 v2 读取。
3. 启动顺序：fake backend emit-after-start 测试；TermNotEmpty 回退。
4. e2e（Xvfb）：输出 100 行 → 保存/退出 → 重启 → 能向上滚回最后 100 行；
   关闭 opt-in 时行为与今天一致；异常崩溃走 `.bak` 时历史按旧快照（可能没有）；
   `scripts/e2e_scrollback_hidpi.sh` 覆盖 2× `SLINT_SCALE_FACTOR` 保存/恢复。
5. 15m soak：RSS/PSS/线程/FD；重点看 session 文件大小和 autosave 阻塞。
6. 文档：README 已知限制删除该条，写明 opt-in/上限/隐私。

## 8. 实施顺序（18:00 后，约 1–2 个块）

1. core `PaneHandle::new_empty/start` 两阶段 + fake backend 测试（不接 UI）。
2. session v3 codec（gzip+base64、预算、v2 兼容）+ 单测。
3. capture/restore 接线（先退出时导出；autosave 仍布局）。
4. 设置项 + 文案 + e2e + 15m soak。
