// SPDX-License-Identifier: GPL-3.0-only
//! Local, sanitized crash reports.
//!
//! Panics already go to stderr and the per-run log. In addition we write a
//! small, bounded, redacted report under the state directory so the next
//! launch (and `--diagnose` / `xtervo diag`) can point at it. Reports are
//! local only: nothing is uploaded or sent over the network.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xtervo_diagnostics::doctor::{redact::is_sensitive_key, redact_text};

const MAX_REPORTS: usize = 5;
const MAX_REPORT_BYTES: usize = 128 * 1024;
const MAX_PANIC_BYTES: usize = 8 * 1024;
const MAX_ARGS_BYTES: usize = 4 * 1024;
const MAX_BACKTRACE_BYTES: usize = 64 * 1024;
const MAX_LOG_LINES: usize = 40;
const MAX_LOG_BYTES: usize = 32 * 1024;
const MAX_REPORT_READ_BYTES: u64 = 256 * 1024;
const NOTIFIED_FILE: &str = ".notified";

const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMIT: &str = env!("XTERVO_GIT_COMMIT");
const DIRTY: &str = env!("XTERVO_GIT_DIRTY");
const BUILT: &str = env!("XTERVO_BUILD_TIME");
const TARGET: &str = env!("XTERVO_BUILD_TARGET");

/// Crash report directory. Priority:
/// 1. `XTERVO_CRASH_DIR` (explicit override for tests/portable runs);
/// 2. `XTERVO_LOG_DIR`: `.../logs` maps to sibling `.../crash`, other paths
///    map to `<path>/crash` so isolated test directories stay isolated;
/// 3. `$XDG_STATE_HOME/xtervo/crash`;
/// 4. `~/.local/state/xtervo/crash`.
pub fn dir() -> PathBuf {
    dir_from(
        std::env::var_os("XTERVO_CRASH_DIR").as_deref(),
        std::env::var_os("XTERVO_LOG_DIR").as_deref(),
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn dir_from(
    crash_dir: Option<&std::ffi::OsStr>,
    log_dir: Option<&std::ffi::OsStr>,
    xdg_state: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(p) = crash_dir.filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = log_dir.filter(|p| !p.is_empty()) {
        let log_dir = PathBuf::from(p);
        if log_dir.file_name().and_then(|n| n.to_str()) == Some("logs") {
            if let Some(parent) = log_dir.parent() {
                if !parent.as_os_str().is_empty() {
                    return parent.join("crash");
                }
            }
        }
        return log_dir.join("crash");
    }
    if let Some(p) = xdg_state.filter(|p| !p.is_empty()) {
        return PathBuf::from(p).join("xtervo").join("crash");
    }
    let home = home
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local")
        .join("state")
        .join("xtervo")
        .join("crash")
}

/// Metadata about local crash reports for diagnostics (read-only).
#[derive(Clone, Debug, Default)]
pub struct CrashStatus {
    pub dir: PathBuf,
    pub reports: Vec<PathBuf>,
    pub unread: Vec<PathBuf>,
    pub latest: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct CrashNotice {
    pub path: PathBuf,
    pub unread_count: usize,
}

pub fn status() -> CrashStatus {
    status_in(&dir())
}

fn status_in(dir: &Path) -> CrashStatus {
    let reports = list_reports(dir);
    let notified = read_notified(dir);
    let unread: Vec<PathBuf> = reports
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !notified.contains(n))
        })
        .cloned()
        .collect();
    CrashStatus {
        dir: dir.to_path_buf(),
        latest: reports.last().cloned(),
        reports,
        unread,
    }
}

/// Return the newest unread report and mark all currently existing reports as
/// notified. Does not modify report files themselves.
pub fn take_unread_notice() -> Option<CrashNotice> {
    take_unread_notice_in(&dir())
}

fn take_unread_notice_in(dir: &Path) -> Option<CrashNotice> {
    let reports = list_reports(dir);
    if reports.is_empty() {
        return None;
    }
    let notified = read_notified(dir);
    let unread: Vec<PathBuf> = reports
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !notified.contains(n))
        })
        .cloned()
        .collect();
    if unread.is_empty() {
        return None;
    }
    let latest = unread.last().cloned()?;
    let names: BTreeSet<String> = reports
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
        .collect();
    let _ = write_notified(dir, &names);
    Some(CrashNotice {
        path: latest,
        unread_count: unread.len(),
    })
}

/// Called once during normal startup after logging is ready. Prints a concise
/// notice (also appended directly to the log file so short-lived headless
/// runs such as `--diagnose` still persist it).
pub fn notify_on_startup() {
    let Some(notice) = take_unread_notice() else {
        return;
    };
    let path = notice.path.display();
    let message = if notice.unread_count > 1 {
        format!(
            "[crash] 检测到 {} 份未读崩溃报告（最新：{path}）；查看：xtervo --diagnose 或 xtervo diag crash",
            notice.unread_count
        )
    } else {
        format!("[crash] 检测到未读崩溃报告：{path}；查看：xtervo --diagnose 或 xtervo diag crash")
    };
    eprintln!("{message}");
    crate::logging::append_line(&message);
}

/// Read a crash report for diagnostic display, bounded to a safe size.
pub fn read_report(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_READ_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REPORT_READ_BYTES {
        bytes.truncate(MAX_REPORT_READ_BYTES as usize);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Write a sanitized crash report for the current panic. Never panics; returns
/// `None` on I/O failure so the panic hook can still print the original panic.
pub fn write_panic_report(info: &str, backtrace: &str) -> Option<PathBuf> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let env_secrets = sensitive_env_values();
    let raw_args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let log_tail = read_log_tail().unwrap_or_default();
    let meta = ReportMeta {
        version: VERSION,
        commit: COMMIT,
        dirty: DIRTY == "1",
        built: BUILT,
        target: TARGET,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        kernel: kernel_release(),
        ts_secs: now.as_secs(),
        pid: std::process::id(),
        panic: info,
        backtrace,
        args: &raw_args,
        log_tail: &log_tail,
    };
    let content = format_report(&meta, &env_secrets);
    write_report_in(&dir(), &content, now.as_secs(), now.subsec_millis() as u32)
}

/// Redact CLI arguments for both logs and crash reports. Returns the display
/// arguments and appends any extracted secret values to `secrets`.
pub(crate) fn sanitize_cli_args(args: &[String], secrets: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut redact_next = false;
    for raw in args {
        if redact_next {
            if !raw.is_empty() {
                secrets.push(raw.clone());
            }
            out.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
        }
        if let Some(rest) = raw.strip_prefix("--").or_else(|| raw.strip_prefix('-')) {
            if let Some((flag, value)) = rest.split_once('=') {
                if is_sensitive_name(flag) {
                    if !value.is_empty() {
                        secrets.push(value.to_string());
                    }
                    out.push(format!("--{flag}=[REDACTED]"));
                    continue;
                }
            }
            if is_sensitive_name(rest) || is_sensitive_name(raw) {
                out.push(raw.clone());
                redact_next = true;
                continue;
            }
        }
        if let Some((key, value)) = raw.split_once('=') {
            let valid_env_key = key
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
            if valid_env_key && is_sensitive_name(key) {
                if !value.is_empty() {
                    secrets.push(value.to_string());
                }
                out.push(format!("{key}=[REDACTED]"));
                continue;
            }
        }
        out.push(redact_text(raw).0);
    }
    out
}

fn sanitize_text_with(input: &str, secrets: &[String]) -> String {
    let mut text = scrub_literal_secrets(input, secrets);
    text = redact_text(&text).0;
    // Redaction may reveal or preserve pieces; scrub literals once more.
    scrub_literal_secrets(&text, secrets)
}

fn scrub_literal_secrets(input: &str, secrets: &[String]) -> String {
    let mut unique: Vec<&str> = secrets
        .iter()
        .map(String::as_str)
        .filter(|s| s.len() >= 3 && !s.trim().is_empty())
        .filter(|s| !matches!(*s, "[REDACTED]" | "true" | "false" | "yes" | "no" | "none" | "null"))
        .collect();
    unique.sort_by_key(|s| std::cmp::Reverse(s.len()));
    unique.dedup();
    let mut out = input.to_string();
    for secret in unique {
        if out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

fn sensitive_env_values() -> Vec<String> {
    let mut values = Vec::new();
    for (key, value) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if !looks_sensitive_env_key(&key) {
            continue;
        }
        let value = value.to_string_lossy();
        let value = value.trim();
        if value.len() >= 3 {
            values.push(value.to_string());
        }
    }
    values
}

fn looks_sensitive_env_key(key: &str) -> bool {
    is_sensitive_name(key)
}

fn is_sensitive_name(key: &str) -> bool {
    if is_sensitive_key(key) {
        return true;
    }
    let normalized: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    normalized.contains("secret")
        || normalized.contains("token")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("passphrase")
        || normalized.contains("apikey")
        || normalized.contains("privatekey")
        || normalized.contains("credential")
        || normalized.contains("authorization")
        || normalized.ends_with("auth")
        || normalized.ends_with("cookie")
}

struct ReportMeta<'a> {
    version: &'a str,
    commit: &'a str,
    dirty: bool,
    built: &'a str,
    target: &'a str,
    os: &'a str,
    arch: &'a str,
    kernel: Option<String>,
    ts_secs: u64,
    pid: u32,
    panic: &'a str,
    backtrace: &'a str,
    args: &'a [String],
    log_tail: &'a str,
}

fn format_report(meta: &ReportMeta<'_>, env_secrets: &[String]) -> String {
    let mut extra_secrets = Vec::new();
    let args = sanitize_cli_args(meta.args, &mut extra_secrets);
    let mut secrets = env_secrets.to_vec();
    secrets.extend(extra_secrets);
    let clean_panic = truncate_with_marker(
        &sanitize_text_with(meta.panic, &secrets),
        MAX_PANIC_BYTES,
    );
    let clean_backtrace = truncate_with_marker(
        &sanitize_text_with(meta.backtrace, &secrets),
        MAX_BACKTRACE_BYTES,
    );
    let clean_args = truncate_with_marker(
        &sanitize_text_with(&args.join(" "), &secrets),
        MAX_ARGS_BYTES,
    );
    let clean_log = truncate_with_marker(
        &sanitize_text_with(meta.log_tail, &secrets),
        MAX_LOG_BYTES,
    );
    let commit = if meta.dirty {
        format!("{} (dirty)", meta.commit)
    } else {
        meta.commit.to_string()
    };
    let os = match &meta.kernel {
        Some(kernel) if !kernel.is_empty() => format!("{} {} ({kernel})", meta.os, meta.arch),
        _ => format!("{} {}", meta.os, meta.arch),
    };
    let report = format!(
        "xtervo crash report v1\n\
version: {}\n\
commit: {}\n\
built: {}\n\
target: {}\n\
time: {} ({})\n\
os: {}\n\
pid: {}\n\
args:\n{}\n\
panic:\n{}\n\
backtrace:\n{}\n\
recent log (last {} lines):\n{}\n",
        meta.version,
        commit,
        meta.built,
        meta.target,
        utc_timestamp(meta.ts_secs),
        meta.ts_secs,
        os,
        meta.pid,
        if clean_args.trim().is_empty() {
            "(none)".to_string()
        } else {
            clean_args
        },
        clean_panic,
        clean_backtrace,
        MAX_LOG_LINES,
        if clean_log.trim().is_empty() {
            "(none)".to_string()
        } else {
            clean_log
        }
    );
    let report = scrub_literal_secrets(&report, &secrets);
    truncate_with_marker(&report, MAX_REPORT_BYTES)
}

fn truncate_with_marker(input: &str, max: usize) -> String {
    if input.len() <= max {
        return input.to_string();
    }
    let marker = "\n... [truncated]\n";
    let cut = max.saturating_sub(marker.len());
    format!("{}{}", truncate_utf8(input, cut), marker)
}

fn truncate_utf8(input: &str, max: usize) -> &str {
    if input.len() <= max {
        return input;
    }
    let mut end = max;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn read_log_tail() -> Option<String> {
    let path = crate::logging::path()?;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(MAX_LOG_BYTES as u64);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_LOG_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_LOG_BYTES {
        let drop = buf.len() - MAX_LOG_BYTES;
        buf.drain(..drop);
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    let tail = &lines[lines.len().saturating_sub(MAX_LOG_LINES)..];
    Some(tail.join("\n"))
}

fn kernel_release() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

fn write_report_in(
    dir: &Path,
    content: &str,
    ts_secs: u64,
    millis: u32,
) -> Option<PathBuf> {
    create_private_dir(dir).ok()?;
    let pid = std::process::id();
    let mut path = None;
    for attempt in 0..100u32 {
        let name = if attempt == 0 {
            format!("crash-{ts_secs:010}-{millis:03}-{pid}.txt")
        } else {
            format!("crash-{ts_secs:010}-{millis:03}-{pid}-{attempt}.txt")
        };
        let candidate = dir.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(&candidate) {
            Ok(mut file) => {
                if file.write_all(content.as_bytes()).is_err() || file.sync_all().is_err() {
                    let _ = fs::remove_file(&candidate);
                    return None;
                }
                let _ = fs::set_permissions(&candidate, fs::Permissions::from_mode(0o600));
                path = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    let path = path?;
    prune_reports(dir);
    Some(path)
}

fn list_reports(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut reports: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            // Ignore internal markers (`.notified`, temp staging files). Any
            // other regular file in the dedicated crash directory is treated
            // as a report so manually copied/synthetic reports are visible.
            if name.starts_with('.') {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.file_type().is_file() {
                return None;
            }
            Some(entry.path())
        })
        .collect();
    reports.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    reports
}

fn prune_reports(dir: &Path) {
    let reports = list_reports(dir);
    if reports.len() <= MAX_REPORTS {
        return;
    }
    let remove = reports.len() - MAX_REPORTS;
    for path in reports.into_iter().take(remove) {
        let _ = fs::remove_file(path);
    }
    // Drop stale names from the notified marker if present.
    let remaining: BTreeSet<String> = list_reports(dir)
        .into_iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
        .collect();
    if let Ok(notified) = fs::read_to_string(dir.join(NOTIFIED_FILE)) {
        let current: BTreeSet<String> = notified
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .filter(|line| remaining.contains(*line))
            .map(str::to_string)
            .collect();
        let _ = write_notified(dir, &current);
    }
}

fn read_notified(dir: &Path) -> BTreeSet<String> {
    fs::read_to_string(dir.join(NOTIFIED_FILE))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn write_notified(dir: &Path, names: &BTreeSet<String>) -> std::io::Result<()> {
    create_private_dir(dir)?;
    let path = dir.join(NOTIFIED_FILE);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(&path)?;
    for name in names {
        writeln!(file, "{name}")?;
    }
    file.sync_all()?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn utc_timestamp(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (hour, min, sec) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe as i64 + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_meta<'a>(args: &'a [String], log: &'a str) -> ReportMeta<'a> {
        ReportMeta {
            version: "9.9.9",
            commit: "deadbeefcafe",
            dirty: false,
            built: "2030-01-01T00:00:00Z",
            target: "x86_64-unknown-linux-gnu",
            os: "linux",
            arch: "x86_64",
            kernel: Some("6.8.0-test".to_string()),
            ts_secs: 1_767_225_600,
            pid: 4242,
            panic: "thread 'main' panicked at src/main.rs:1:1:\nboom password=hunter2",
            backtrace: "   0: xtervo::main\n   1: std::panicking::begin_panic",
            args,
            log_tail: log,
        }
    }

    #[test]
    fn report_includes_metadata_and_log_tail() {
        let args = vec!["--window".to_string(), "/tmp/plain".to_string()];
        let meta = sample_meta(&args, "line one\nplain tokenizer line\nlast line");
        let report = format_report(&meta, &[]);
        assert!(report.starts_with("xtervo crash report v1\n"));
        assert!(report.contains("version: 9.9.9"));
        assert!(report.contains("commit: deadbeefcafe"));
        assert!(report.contains("time: 2026-01-01T00:00:00Z"));
        assert!(report.contains("os: linux x86_64 (6.8.0-test)"));
        assert!(report.contains("backtrace:\n   0: xtervo::main"));
        assert!(report.contains("last line"));
        assert!(report.contains("--window /tmp/plain"));
    }

    #[test]
    fn report_redacts_secrets_args_env_and_logs() {
        let args = vec![
            "xtervo".to_string(),
            "--token".to_string(),
            "cli-token-abcdef".to_string(),
            "--api-key=sk-live-123456".to_string(),
            "--passphrase".to_string(),
            "phrase-secret".to_string(),
            "PASSWORD=argpass".to_string(),
            "https://alice:s3cr3t@example.invalid/x?token=qsecret".to_string(),
        ];
        let log = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123\n\
                   api_key=logsecret\n\
                   env leak: env-secret-value\n\
                   plain line";
        let meta = sample_meta(&args, log);
        let env_secrets = vec!["env-secret-value".to_string()];
        let report = format_report(&meta, &env_secrets);
        for secret in [
            "cli-token-abcdef",
            "sk-live-123456",
            "argpass",
            "phrase-secret",
            "alice",
            "s3cr3t",
            "qsecret",
            "logsecret",
            "env-secret-value",
            "eyJhbGciOiJIUzI1NiJ9",
            "hunter2",
        ] {
            assert!(
                !report.contains(secret),
                "secret leaked: {secret:?} in {report}"
            );
        }
        assert!(report.contains("--token [REDACTED]"));
        assert!(report.contains("--passphrase [REDACTED]"));
        assert!(report.contains("PASSWORD=[REDACTED]"));
        assert!(report.contains("plain line"));
    }

    #[test]
    fn report_is_bounded_and_truncates_utf8_safely() {
        let big_bt = format!("backtrace {}", "框架".repeat(100_000));
        let big_log = format!("start\n{}", "日志行\n".repeat(50_000));
        let big_panic = format!("panic {}", "错误".repeat(20_000));
        let args = vec!["arg".to_string(); 10_000];
        let meta = ReportMeta {
            panic: &big_panic,
            backtrace: &big_bt,
            args: &args,
            log_tail: &big_log,
            ..sample_meta(&[], "")
        };
        let report = format_report(&meta, &[]);
        assert!(report.len() <= MAX_REPORT_BYTES, "{}", report.len());
        assert!(report.contains("[truncated]"));
        assert!(std::str::from_utf8(report.as_bytes()).is_ok());
    }

    #[test]
    fn write_retains_last_five_with_private_permissions() {
        let base = std::env::temp_dir().join(format!(
            "xtervo-crash-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let dir = base.join("crash");
        let mut paths = Vec::new();
        for i in 0..7u64 {
            let p = write_report_in(&dir, &format!("report {i}\n"), 1_700_000_000 + i, 0)
                .expect("write report");
            paths.push(p);
        }
        let reports = list_reports(&dir);
        assert_eq!(reports.len(), MAX_REPORTS);
        assert!(!paths[0].exists() && !paths[1].exists());
        assert!(paths[6].exists());
        let mode = fs::metadata(&paths[6]).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "report mode {mode:o}");
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "dir mode {dir_mode:o}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unread_notice_is_emitted_once_and_exposes_latest_path() {
        let base = std::env::temp_dir().join(format!(
            "xtervo-crash-notice-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let dir = base.join("crash");
        let first = write_report_in(&dir, "first\n", 1_700_000_001, 0).unwrap();
        let second = write_report_in(&dir, "second\n", 1_700_000_002, 0).unwrap();
        let status = status_in(&dir);
        assert_eq!(status.reports.len(), 2);
        assert_eq!(status.unread.len(), 2);
        assert_eq!(status.latest.as_deref(), Some(second.as_path()));

        let notice = take_unread_notice_in(&dir).expect("unread notice");
        assert_eq!(notice.unread_count, 2);
        assert_eq!(notice.path, second);
        assert!(notice.path.exists());
        assert!(first.exists(), "notification must not remove reports");
        assert!(take_unread_notice_in(&dir).is_none(), "notice must be once");

        let third = write_report_in(&dir, "third\n", 1_700_000_003, 0).unwrap();
        let notice = take_unread_notice_in(&dir).expect("new unread notice");
        assert_eq!(notice.unread_count, 1);
        assert_eq!(notice.path, third);
        let mode = fs::metadata(dir.join(NOTIFIED_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn crash_dir_respects_explicit_override_and_log_sibling() {
        use std::ffi::OsStr;
        assert_eq!(
            dir_from(
                None,
                Some(OsStr::new("/tmp/state/logs")),
                Some(OsStr::new("/var/state")),
                Some(OsStr::new("/home/u")),
            ),
            PathBuf::from("/tmp/state/crash")
        );
        assert_eq!(
            dir_from(
                Some(OsStr::new("/tmp/explicit-crash")),
                Some(OsStr::new("/tmp/state/logs")),
                None,
                None,
            ),
            PathBuf::from("/tmp/explicit-crash")
        );
        assert_eq!(
            dir_from(None, None, Some(OsStr::new("/var/state")), None),
            PathBuf::from("/var/state/xtervo/crash")
        );
        assert_eq!(
            dir_from(None, Some(OsStr::new("/tmp/custom")), None, None),
            PathBuf::from("/tmp/custom/crash")
        );
        assert_eq!(
            dir_from(None, None, None, Some(OsStr::new("/home/u"))),
            PathBuf::from("/home/u/.local/state/xtervo/crash")
        );
    }

    #[test]
    fn child_panic_probe() {
        if std::env::var_os("XTERVO_TEST_CRASH_CHILD").is_none() {
            return;
        }
        crate::logging::init();
        panic!(
            "child crash probe password=topsecret token=ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        );
    }

    #[test]
    fn panic_hook_writes_sanitized_report_in_child_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe().expect("current test exe");
        let output = std::process::Command::new(exe)
            .arg("crash::tests::child_panic_probe")
            .arg("--exact")
            .arg("--nocapture")
            .env("XTERVO_TEST_CRASH_CHILD", "1")
            .env("XTERVO_CRASH_DIR", dir.path())
            .env("XTERVO_LOG", "0")
            .output()
            .expect("spawn child test");
        assert!(
            !output.status.success(),
            "child panic probe should fail its test; stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reports = list_reports(dir.path());
        assert_eq!(reports.len(), 1, "expected one crash report");
        let report = fs::read_to_string(&reports[0]).expect("read crash report");
        assert!(report.contains("version: "), "{report}");
        assert!(report.contains("backtrace:"), "{report}");
        assert!(report.contains("child crash probe"), "{report}");
        assert!(!report.contains("topsecret"), "{report}");
        assert!(
            !report.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "{report}"
        );
        let mode = fs::metadata(&reports[0])
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "report mode {mode:o}");
    }

    #[test]
    fn timestamp_is_utc() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_767_225_600), "2026-01-01T00:00:00Z");
    }
}
