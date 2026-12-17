# 磁盘卫生流程（Disk Hygiene）

> 强制规则，2026-12-17 起执行。背景：2026-12-16 检查发现工作区生成物曾占用约 400GB
> （`target/` 199GB、`.tmp/` 166GB，其中包含 30 个旧 worktree 的 debug target、
> 旧发布二进制与实验日志），磁盘使用率一度到 98%。根因是实验/构建后没有清理，
> 旧数据长期留在被 `.gitignore` 忽略的目录里，`git status` 看不到。

## 原则

1. **实验数据是一次性的**：每次实验/大构建前清掉上一次的 scratch；对照需要时只保留
   当前实验目录；对照完成立刻删除。只把结论写入 `docs/`/CHANGELOG，不保留大文件。
2. **需要长期保留的小证据**：只放 `.logs/keep/`（小 Markdown/文本，预算 <1MB）或
   仓库正式证据目录 `docs/evidence/`；图片/soak 日志/构建产物不做长期存档。
3. **构建缓存不算资产**：`target/debug`、worktree 的 `target/`/`.target-*` 都是可重建
   缓存；`target/release` 打包后按需 `--release` 清理；`dist/` 只放当前发布产物，
   旧版本包不留在本地。
4. **离线依赖保留**：`.cargo/`（离线 registry/依赖）与 `.perf/`（Xvfb/Openbox 等 e2e
   工具）是运行所需的共享缓存，不纳入清理预算。
5. **不删源码/证据/活跃 worktree**：脚本只清生成物和 scratch；未合并且有改动的
   worktree 保留，合并后由 `gc --worktrees` 清理；不碰已跟踪文件。

## 使用方式

```bash
# 1. 实验/大构建/GPU e2e 前：清上一次 scratch，创建本次实验目录
scripts/disk_hygiene.sh begin gpu-opacity-debug
# 本次日志/截图放 .logs/exp-gpu-opacity-debug/

# 2. 做实验/对照（需要时保留 .logs/exp-gpu-opacity-debug 及 target 直到对照结束）

# 3. 对照结束：记录结论后清理本次实验 + target/debug + 临时截图/profile
scripts/disk_hygiene.sh finish gpu-opacity-debug
# 若对照还没结束，可先不 finish；临时 --keep 只用于跨越短暂中断
scripts/disk_hygiene.sh finish gpu-opacity-debug --keep

# 4. 定期清理过期 scratch/旧 dist/旧 worktree 构建产物
scripts/disk_hygiene.sh gc --days 3
# 发布/大扫除：清理 dist、.tmp 非 worktree 数据、worktree 构建物与已合并 worktree
scripts/disk_hygiene.sh gc --all --release --worktrees

# 5. 检查预算（超出返回非 0）
scripts/disk_hygiene.sh status --check
```

## 预算（`status --check` 强制检查）

| 路径 | 预算 | 说明 |
|---|---:|---|
| `.logs/` | ≤ 200 MB | 当前实验日志；keep 仅留小文本 |
| `.tmp/` | ≤ 512 MB | 非 worktree scratch；worktree 源码保留，target 清掉 |
| `dist/` | ≤ 512 MB | 只允许当前发布产物/必要备份 |
| `dist-preview/` | ≤ 64 MB | 旧预览包定期删 |
| `target/debug/` | ≤ 1 GB | 实验结束必须清空（`finish` 自动删） |
| `target/release/` | 警告 > 20 GB | 打包完成后 `gc --release` 清理 |
| 剩余磁盘 | ≥ 50 GB | 重构建前检查，低于阈值先清理 |

`.cargo/`、`.perf/` 不参与预算；`.git` 不计入。

## 禁止事项

- 不在 `.logs/`、`.tmp/`、`dist/`、`dist-preview/`、`target/` 长期堆放大文件；
- 不把 15MB+ 的 `xwd`/截图、Chrome profile、Docker target、旧 worktree 的
  target 留在工作区；
- 不用 `git status` 判断磁盘是否干净——这些目录都被忽略，必须用
  `scripts/disk_hygiene.sh status`/`du` 检查；
- 不在白天/实验间隙无清理地连续跑几十次 debug 构建（会产生 100GB+ incremental）。

## 一次性清理记录

2026-12-17 清理后：工作区从约 465GB 降到约 2.5GB（主要剩余 `.cargo/` 2.1GB 离线缓存
与 `.perf/` 6.7MB 测试工具，未删除）；`target/`、旧 `dist/`/`dist-preview/`、
`.logs` 旧实验、`.codex-home/`、`.downloads/` 与陈旧 `.tmp` 已移除，剩余 5 个
未合并/有改动 worktree 约 102MB。
