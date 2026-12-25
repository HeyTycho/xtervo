// SPDX-License-Identifier: GPL-3.0-only
//! 运行日志：把 stderr（含 panic）同时写进按次启动的日志文件。
//!
//! 现有代码大量使用 `eprintln!`，这里不逐一改造，而是在启动时用 pipe + dup2
//! 把 fd 2 接到一个 tee 线程：原始 stderr 与日志文件各写一份。这样：
//! - 正常启动/崩溃/panic 的日志都能在文件里看到；
//! - 用户报问题时只要给出日志路径（`xtervo --diagnose` 会打印）；
//! - `XTERVO_LOG=0` 可完全关闭；`XTERVO_LOG_DIR` 可改目录。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static INIT: Once = Once::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// `tee_stderr` 保存的原始 stderr fd；exec 回退前必须恢复，否则新进程继承
/// 一个没有 reader 的 pipe，日志/panic 输出会全部丢失。
static SAVED_STDERR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

const MAX_FILES: usize = 8;

/// 日志目录：`XTERVO_LOG_DIR` > `XDG_STATE_HOME/xtervo/logs` > `~/.local/state/xtervo/logs`。
pub fn dir() -> PathBuf {
    if let Some(p) = std::env::var_os("XTERVO_LOG_DIR") {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(p).join("xtervo").join("logs");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local")
        .join("state")
        .join("xtervo")
        .join("logs")
}

pub fn path() -> Option<PathBuf> {
    LOG_PATH.get().cloned()
}

pub fn init() {
    INIT.call_once(|| {
        // panic 始终打印（哪怕 XTERVO_LOG=0），便于终端里直接看到；
        // 同时尽力写一份本地脱敏崩溃报告（写失败不影响 panic 输出）。
        std::panic::set_hook(Box::new(|info| {
            let bt = std::backtrace::Backtrace::force_capture();
            let info_text = info.to_string();
            let bt_text = bt.to_string();
            let crash_path = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::crash::write_panic_report(&info_text, &bt_text)
            }))
            .ok()
            .flatten();
            if let Some(path) = crash_path {
                eprintln!("[crash] 已写入本地崩溃报告: {}", path.display());
            }
            eprintln!("\n[panic] {info}\nbacktrace:\n{bt}");
        }));

        if std::env::var("XTERVO_LOG").ok().as_deref() == Some("0") {
            return;
        }
        let dir = dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("[log] 创建日志目录失败 {}: {e}", dir.display());
            return;
        }
        rotate(&dir);
        let path = dir.join(format!("xtervo-{}.log", now_secs()));
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(
                    f,
                    "=== xtervo {} started (epoch {}) ===",
                    env!("CARGO_PKG_VERSION"),
                    now_secs()
                );
                let args: Vec<String> = std::env::args().collect();
                let mut secrets = Vec::new();
                let safe_args = crate::crash::sanitize_cli_args(&args, &mut secrets);
                let _ = writeln!(f, "pid={} args={:?}", std::process::id(), safe_args);
                for key in [
                    "DISPLAY",
                    "WAYLAND_DISPLAY",
                    "WAYLAND_SOCKET",
                    "XDG_SESSION_TYPE",
                    "XDG_CURRENT_DESKTOP",
                    "SLINT_BACKEND",
                    "TERM",
                    "SHELL",
                    "XTERVO_CONFIG",
                    "XTERVO_PROFILES",
                ] {
                    let _ = writeln!(f, "{key}={:?}", std::env::var(key).ok());
                }
                let facts = crate::platform::SessionFacts::from_env();
                let _ = writeln!(
                    f,
                    "platform_hint={} xwayland={}",
                    facts.hint().label(),
                    facts.xwayland_likely()
                );
                let _ = LOG_PATH.set(path.clone());
                tee_stderr(&path);
                eprintln!("[log] 日志文件: {}", path.display());
            }
            Err(e) => eprintln!("[log] 打开日志失败 {}: {e}", path.display()),
        }
    });
}

/// 把 fd 2 从 tee pipe 恢复到原始 stderr（exec 进程替换前调用）。
pub fn restore_stderr() {
    let saved = SAVED_STDERR.swap(-1, std::sync::atomic::Ordering::Relaxed);
    if saved >= 0 {
        unsafe {
            // 不要 close(saved)：tee 线程仍持有这个 fd，重复 close 可能误关
            // 其他线程刚复用的 fd。dup2 只增加一个引用，进程 exec 后自然清理。
            libc::dup2(saved, 2);
        }
    }
}

/// 追加一行到当前日志文件（panic hook / 启动通知等需要同步落盘的场景）。
pub fn append_line(line: &str) {
    let Some(path) = path() else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().append(true).open(&path) {
        let _ = writeln!(file, "{line}");
    }
}

/// 最后 `n` 行（诊断用；文件很小，直接读）。
pub fn tail(n: usize) -> Vec<String> {
    let Some(path) = path() else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 当前 epoch 毫秒。
///
/// 只给“事件到达/UI 处理”这类延迟日志用：测试脚本在同机用
/// `date +%s%3N` 打点，两边时间戳可直接相减得到端到端延迟。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn rotate(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            let stamp = name
                .strip_prefix("xtervo-")?
                .strip_suffix(".log")?
                .parse()
                .ok()?;
            Some((stamp, p))
        })
        .collect();
    files.sort_by_key(|(t, _)| *t);
    while files.len() >= MAX_FILES {
        let (_, p) = files.remove(0);
        let _ = fs::remove_file(p);
    }
}

/// 把 fd 2 接到 pipe；后台线程把内容同时写回原 stderr 和日志文件。
fn tee_stderr(path: &Path) {
    use std::os::fd::FromRawFd;
    unsafe {
        let saved = libc::dup(2);
        if saved >= 0 {
            SAVED_STDERR.store(saved, std::sync::atomic::Ordering::Relaxed);
        }
        if saved < 0 {
            return;
        }
        let mut fds = [0i32; 2];
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            libc::close(saved);
            return;
        }
        if libc::dup2(fds[1], 2) < 0 {
            libc::close(saved);
            libc::close(fds[0]);
            libc::close(fds[1]);
            return;
        }
        libc::close(fds[1]);
        let read_fd = fds[0];
        let log_path = path.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("log-tee".into())
            .spawn(move || {
                let mut pipe = File::from_raw_fd(read_fd);
                let mut orig = File::from_raw_fd(saved);
                let mut log = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                    .ok();
                let mut buf = [0u8; 8192];
                loop {
                    match std::io::Read::read(&mut pipe, &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let _ = orig.write_all(&buf[..n]);
                            if let Some(f) = log.as_mut() {
                                let _ = f.write_all(&buf[..n]);
                            }
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            // 线程起不来就恢复 stderr，避免写满 pipe 后卡死。
            eprintln!("[log] tee 线程启动失败: {e}");
            let _ = libc::dup2(saved, 2);
            libc::close(saved);
        }
    }
}
