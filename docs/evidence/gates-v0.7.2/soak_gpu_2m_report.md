# xtervo 稳定性 soak 报告（W-07）

- 结论：**PASS**
- 开始：`2026-12-17T10:38:18+08:00`
- worktree：`/home/yt/AIworkspace/xtervo`
- 分支 / commit：`main` / `ef12458`
- 二进制：`/home/yt/AIworkspace/xtervo/target/debug/xtervo`
- SHA256：`11d915ab11c65eb09db2b7c108db8326768fd2c35e717b80bf16c28beb20f7f5`（956364808 bytes）
- 显示：`:143`（Xvfb 1280x800x24，无 :1、无 Xephyr、无 pkill）
- 配置：22 Tab、4 pane、scrollback=2000、gpu-native、Sixel+IIP 开
- GPU-native 证据：adapter=`llvmpipe (LLVM 15.0.7, 256 bits)` backend=Vulkan device_type=Cpu；diagnostics probes=3 native_frames=[5, 1337, 2430] present_frames=[0, 0, 0]（要求 native_frames 持续增长且无 CPU 回退；GPU-native 直接合成时 stage0 present_frames 可为 0）
- 时长：请求 120s，实际采样到 124s；完成 7 个压力 cycle
- 采样：13 次，每 10s；预热基线取 t≥40s 的前 5 个样本

> 说明：这是 headless Xvfb + 软件渲染的 **长时压测**，不是 24h 结论；本报告只覆盖本次实际运行的时长。

## 1. 场景覆盖

| 场景 | 观测值 / 证据 |
|---|---|
| 输出洪峰（cat 大文本 / seq 20 万行） | 发送受控命令 56 条；shell 未确认 0 条 |
| 20+ Tab | 日志最大 `tabs=22`（目标 22） |
| 分屏 | `[ws] split pane=` 3 次（目标 3） |
| 滚轮 / 滚动条 | 每 cycle 12 下 + 8 上，偶数 cycle 拖滚动条 |
| Sixel / IIP | 每 cycle 各 2 张（条纹 + 尺寸参数变体） |
| emoji / 宽字符 / 组合字符 | 每 cycle 120 行，含 ZWJ/旗帜/肤色/组合标记 |
| Settings 打开 / 分类切换 | 打开 4 次，分类切换 24 次 |
| 复制 | `[clipboard] 复制` 12 次 |
| 搜索 | `[ui] find open` 7 次 |
| 窗口 resize | 成功 18/18 次（900x620、1180x740、1100x700） |

## 2. 资源趋势（预热后）

| 指标 | 基线（前 5 样本中位） | 结束（后 5 样本中位） | 变化 | 线性斜率 |
|---|---|---|---|---|
| RSS | 787.4 MiB | 819.2 MiB | +31.8 MiB（+4.0%） | +45.25 MiB/min（R²=0.98） |
| PSS | 754.5 MiB | 785.5 MiB | +31.0 MiB | — |
| 峰值 RSS/PSS | 828.7 / 795.3 MiB | — | — | — |
| CPU | 平均 191.2% | 峰值 218.8% | — | — |
| 线程 | 170 | 170 | +0 | — |
| FD | 121 | 121 | +0 | — |
| 子进程（PTY shell） | 25 | 25 | +0 | — |

## 3. 采样摘要

| 时间 | RSS MiB | PSS MiB | CPU | 线程 | FD | 子进程 | 阶段 |
|---|---|---|---|---|---|---|---|
| 1s | 255.0 | 230.3 | 0.0% | 74 | 24 | 1 | setup |
| 11s | 455.0 | 430.3 | 176.3% | 170 | 121 | 25 | flood |
| 21s | 704.7 | 679.0 | 165.3% | 170 | 121 | 25 | panes |
| 31s | 758.3 | 725.4 | 165.8% | 170 | 121 | 25 | flood |
| 41s | 766.4 | 733.5 | 190.2% | 170 | 121 | 25 | resize |
| 51s | 780.7 | 747.4 | 218.8% | 170 | 121 | 25 | tabs |
| 61s | 787.4 | 754.5 | 156.2% | 170 | 121 | 25 | flood |
| 71s | 790.5 | 757.2 | 199.8% | 170 | 121 | 25 | resize |
| 81s | 806.2 | 772.9 | 203.2% | 170 | 121 | 25 | tabs |
| 91s | 806.2 | 773.3 | 162.7% | 170 | 121 | 25 | flood |
| 101s | 819.2 | 785.5 | 215.1% | 170 | 121 | 25 | panes |
| 112s | 823.8 | 790.5 | 209.0% | 170 | 121 | 25 | copy-search |
| 122s | 828.7 | 795.3 | 166.1% | 170 | 121 | 25 | settings |

## 4. 判定明细

- 硬失败：0 项
- 告警：4 项
  - WARN: RSS 增长需关注：31.8 MiB，斜率 45.25 MiB/min，R²=0.98
  - WARN: 日志出现 error/failed 1 次（不一定是致命错误，见 app.log）
  - WARN: Xvfb 日志出现 error/fatal 1 行
  - WARN: 本次仅 124s 的短跑；内存斜率只作门禁参考，不能外推 24h

## 5. 限制

- 未运行 24h；不能把本次结果当作 24h/72h 稳定性结论。
- headless Xvfb + gpu-native；未验证真实 GPU、Wayland/compositor、IME、音频。
- 单窗口 22 Tab + 4 pane；未覆盖多窗口、SSH/SFTP/Serial/Telnet、插件、Vault 解锁等外部 I/O。
- 滚动/复制/搜索通过 XTest 注入；Xvfb 没有真实输入设备/剪贴板管理器，复制只验证应用日志与堆栈，不等价于真机剪贴板体验。
- 内存判定是启发式阈值（RSS/PSS + 线性斜率 + R²），短跑波动会被标注为 WARN；泄漏最终需更长跑 + 堆分析确认。
- 整个脚本只 kill 自己记录的 Xvfb/Openbox/xtervo PID；不占用 :1、不启动 Xephyr、不使用 pkill。

## 6. 复现

```bash
cd /home/yt/AIworkspace/xtervo
DURATION=2m  ./scripts/soak.sh   # 快速门禁
DURATION=30m BIN=$PWD/target/release/xtervo ./scripts/soak.sh
```

## 7. 证据文件

- `samples.csv`：逐次采样（RSS/PSS/CPU/线程/FD/存活/日志错误）
- `app.log` / `logs/xtervo-*.log`：应用 stderr 与按次日志
- `xvfb.log` / `openbox.log`：X server / WM
- `shots/`：start/settings/end 截图（如环境有 ffmpeg）
- `summary.json`：机器可读判定
