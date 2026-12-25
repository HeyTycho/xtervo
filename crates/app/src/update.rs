// SPDX-License-Identifier: GPL-3.0-only
//! Headless self-update: `xtervo --check-update` / `xtervo --update`.
//!
//! Security model mirrors `scripts/install-release.sh`:
//! - release metadata is parsed as JSON and never executed;
//! - tag/version and generated asset names are validated before any URL is built;
//! - tarball, `SHA256SUMS` and optional `SHA256SUMS.asc` are downloaded with
//!   curl into a private temp directory;
//! - SHA-256 is always verified; if a fixed GPG key is configured, `gpgv` must
//!   verify `SHA256SUMS.asc` (and the optional fingerprint must match);
//! - only the verified package's `install.sh` is executed (`bash install.sh
//!   --prefix ...`), preserving the installer's previous-version/rollback flow.
//!
//! No sudo, no background service, no account/network publishing. The
//! `XTERVO_UPDATE_API_URL` / `XTERVO_RELEASE_BASE_URL` / GPG / prefix
//! environment overrides allow fully offline tests with `file://` or a local
//! HTTP server.

use std::cmp::Ordering;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use flate2::read::GzDecoder;
use serde_json::Value;
use sha2::{Digest, Sha256};

const DEFAULT_API_URL: &str = "https://api.github.com/repos/HeyTycho/xtervo/releases/latest";
const DEFAULT_RELEASE_BASE_URL: &str = "https://github.com/HeyTycho/xtervo/releases/download";
const MAX_API_BYTES: u64 = 1024 * 1024;
const MAX_SUMS_BYTES: u64 = 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 1024 * 1024;
const MAX_KEY_BYTES: u64 = 1024 * 1024;
const MAX_TARBALL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 10_000;
const CONNECT_TIMEOUT_SECS: &str = "15";
const API_MAX_TIME_SECS: &str = "30";
const ASSET_MAX_TIME_SECS: &str = "300";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Check,
    Install,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cli {
    mode: Mode,
    prefix: Option<PathBuf>,
}

#[derive(Default)]
struct UpdateEnv {
    api_url: Option<String>,
    release_base_url: Option<String>,
    gpg_key_file: Option<String>,
    gpg_key: Option<String>,
    gpg_fingerprint: Option<String>,
    prefix: Option<String>,
}

impl UpdateEnv {
    fn from_env() -> Self {
        fn non_empty(name: &str) -> Option<String> {
            env::var(name).ok().filter(|v| !v.is_empty())
        }
        Self {
            api_url: non_empty("XTERVO_UPDATE_API_URL"),
            release_base_url: non_empty("XTERVO_RELEASE_BASE_URL"),
            gpg_key_file: non_empty("XTERVO_GPG_KEY_FILE"),
            gpg_key: non_empty("XTERVO_GPG_KEY"),
            gpg_fingerprint: non_empty("XTERVO_GPG_FINGERPRINT"),
            prefix: non_empty("XTERVO_PREFIX"),
        }
    }
}

/// Entry point used by `main` before logging/UI initialization. Returns
/// `Some(exit_code)` when an update flag was present, otherwise `None`.
pub fn run_if_requested(args: &[String]) -> Option<i32> {
    let cli = match parse_update_cli(args) {
        Ok(Some(cli)) => cli,
        Ok(None) => return None,
        Err(err) => {
            eprintln!("!! {err}");
            return Some(2);
        }
    };
    let env_cfg = UpdateEnv::from_env();
    let result = match cli.mode {
        Mode::Check => run_check(&env_cfg),
        Mode::Install => run_update(&env_cfg, cli.prefix.as_deref()),
    };
    match result {
        Ok(()) => Some(0),
        Err(err) => {
            eprintln!("!! {err}");
            Some(1)
        }
    }
}

fn parse_update_cli(args: &[String]) -> Result<Option<Cli>, String> {
    let requested = args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--check-update" | "--update"));
    if !requested {
        return Ok(None);
    }
    let mut check = false;
    let mut update = false;
    let mut install = false;
    let mut prefix: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--check-update" => check = true,
            "--update" => update = true,
            "--install" => install = true,
            "--prefix" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--prefix 需要目录参数".to_string())?;
                if value.is_empty() {
                    return Err("--prefix 不能为空".to_string());
                }
                prefix = Some(PathBuf::from(value));
                index += 1;
            }
            value if value.starts_with("--prefix=") => {
                let dir = &value["--prefix=".len()..];
                if dir.is_empty() {
                    return Err("--prefix 不能为空".to_string());
                }
                prefix = Some(PathBuf::from(dir));
            }
            other => {
                return Err(format!(
                    "未知的更新参数：{other}（用 xtervo --help 查看用法）"
                ));
            }
        }
        index += 1;
    }
    let mode = if update || (check && install) {
        Mode::Install
    } else {
        Mode::Check
    };
    Ok(Some(Cli { mode, prefix }))
}

fn run_check(cfg: &UpdateEnv) -> Result<(), String> {
    let tmp = TempDir::new("xtervo-update-check")?;
    let current = parse_version(env!("CARGO_PKG_VERSION"))?;
    let (version, latest) = fetch_latest_release(cfg, &tmp)?;
    println!("当前版本: {}", env!("CARGO_PKG_VERSION"));
    println!("最新版本: {version}");
    match latest.cmp(&current) {
        Ordering::Greater => {
            println!("有可用更新: {} -> {version}", env!("CARGO_PKG_VERSION"));
        }
        Ordering::Equal => {
            println!("已是最新版本：{}", env!("CARGO_PKG_VERSION"));
        }
        Ordering::Less => {
            println!(
                "当前版本 {} 高于最新 release {version}，无需更新",
                env!("CARGO_PKG_VERSION")
            );
        }
    }
    Ok(())
}

fn run_update(cfg: &UpdateEnv, cli_prefix: Option<&Path>) -> Result<(), String> {
    let tmp = TempDir::new("xtervo-update")?;
    let current_text = env!("CARGO_PKG_VERSION");
    let current = parse_version(current_text)?;
    let (version, latest) = fetch_latest_release(cfg, &tmp)?;
    println!("当前版本: {current_text}");
    println!("最新版本: {version}");
    if latest.cmp(&current) != Ordering::Greater {
        if latest == current {
            println!("已是最新版本：{current_text}，不下载/不安装");
        } else {
            println!("当前版本 {current_text} 高于最新 release {version}，不执行更新");
        }
        return Ok(());
    }
    let prefix = resolve_prefix(cli_prefix, cfg.prefix.as_deref())?;
    let arch = release_arch()?;
    let assets = asset_names(&version, arch)?;
    let base_env = cfg
        .release_base_url
        .as_deref()
        .unwrap_or(DEFAULT_RELEASE_BASE_URL);
    let bases = candidate_bases(base_env, &version)?;
    println!("== 更新 xtervo {current_text} -> {version} ==");

    let tarball_path = tmp.path().join(&assets.tarball);
    let mut chosen_base: Option<String> = None;
    let mut last_error = String::new();
    for base in &bases {
        let url = format!("{base}/{}", assets.tarball);
        match curl_get(
            &url,
            &tarball_path,
            MAX_TARBALL_BYTES,
            "发布包",
            ASSET_MAX_TIME_SECS,
        ) {
            Ok(()) => {
                chosen_base = Some(base.clone());
                break;
            }
            Err(err) => last_error = err,
        }
    }
    let base = chosen_base.ok_or_else(|| format!("下载发布包失败：{last_error}"))?;
    println!("发布包: {base}/{}", assets.tarball);

    let sums_path = tmp.path().join("SHA256SUMS");
    curl_get(
        &format!("{base}/SHA256SUMS"),
        &sums_path,
        MAX_SUMS_BYTES,
        "SHA256SUMS",
        API_MAX_TIME_SECS,
    )?;

    match prepare_gpg_key(cfg, &tmp)? {
        Some(gpg) => {
            let asc_path = tmp.path().join("SHA256SUMS.asc");
            curl_get(
                &format!("{base}/SHA256SUMS.asc"),
                &asc_path,
                MAX_SIGNATURE_BYTES,
                "SHA256SUMS.asc",
                API_MAX_TIME_SECS,
            )
            .map_err(|err| {
                format!(
                    "已配置发布公钥，但下载 SHA256SUMS.asc 失败：{err}\n   该 release 可能未签名；拒绝安装。"
                )
            })?;
            let signer = verify_gpgv(
                &asc_path,
                &sums_path,
                &gpg,
                &tmp.path().join("gnupg-verify"),
                cfg.gpg_fingerprint.as_deref(),
            )?;
            println!("GPG 签名校验通过（签名指纹：{signer}）");
        }
        None => {
            println!("发布签名校验：未配置公钥");
            println!("只校验 SHA-256 完整性，不验证发布者身份");
        }
    }

    let sums_text = read_text_limited(&sums_path, MAX_SUMS_BYTES, "SHA256SUMS")?;
    let expected = parse_sha256sums(&sums_text, &assets.tarball)?;
    let actual = sha256_file(&tarball_path)?;
    if expected != actual {
        return Err(format!(
            "SHA-256 校验失败，拒绝安装\n   期望：{expected}\n   实际：{actual}"
        ));
    }
    println!("SHA-256 校验通过：{actual}");

    let extract_dir = tmp.path().join("extract");
    create_private_dir(&extract_dir)?;
    let package_root = extract_tarball(&tarball_path, &extract_dir, &version, arch)?;
    let install_script = package_root.join("install.sh");
    let meta = fs::symlink_metadata(&install_script)
        .map_err(|e| format!("发布包里找不到 install.sh（{}）：{e}", install_script.display()))?;
    if !meta.file_type().is_file() {
        return Err("发布包里的 install.sh 不是普通文件，拒绝执行".to_string());
    }
    let canonical_root = fs::canonicalize(&package_root)
        .map_err(|e| format!("无法解析发布包目录 {}：{e}", package_root.display()))?;
    let canonical_script = fs::canonicalize(&install_script)
        .map_err(|e| format!("无法解析 install.sh {}：{e}", install_script.display()))?;
    if !canonical_script.starts_with(&canonical_root) {
        return Err("install.sh 指向发布包目录之外，拒绝执行".to_string());
    }

    println!("== 安装到 {} ==", prefix.display());
    let status = Command::new("bash")
        .arg(&canonical_script)
        .arg("--prefix")
        .arg(&prefix)
        .current_dir(&canonical_root)
        .status()
        .map_err(|e| format!("无法运行包内 install.sh（需要 bash）：{e}"))?;
    if !status.success() {
        return Err(format!(
            "包内 install.sh 失败（退出码 {:?}），更新未完成；旧版本/回滚路径未由更新器改动",
            status.code()
        ));
    }
    let bin = prefix.join("bin").join("xtervo");
    if bin.is_file() {
        println!("完成：已更新 {}", bin.display());
    } else {
        println!("完成：install.sh 已成功运行（prefix={}）", prefix.display());
    }
    Ok(())
}

fn release_arch() -> Result<&'static str, String> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x86_64"),
        "aarch64" => Ok("aarch64"),
        other => Err(format!(
            "只支持 x86_64/aarch64（当前 {other}）；暂无该架构的发布包"
        )),
    }
}

fn resolve_prefix(cli: Option<&Path>, env_prefix: Option<&str>) -> Result<PathBuf, String> {
    let raw = cli
        .map(Path::to_path_buf)
        .or_else(|| env_prefix.filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| {
            env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local"))
        })
        .ok_or_else(|| "HOME 未设置；请用 --prefix 或 XTERVO_PREFIX 指定安装目录".to_string())?;
    let absolute = if raw.is_absolute() {
        raw
    } else {
        env::current_dir()
            .map_err(|e| format!("无法读取当前目录：{e}"))?
            .join(raw)
    };
    let normalized = normalize_absolute_path(&absolute);
    if normalized == Path::new("/") {
        return Err("拒绝以 / 作为 prefix；请用 --prefix /usr 或默认 ~/.local".to_string());
    }
    if normalized.as_os_str().is_empty() {
        return Err("安装根目录为空；请用 --prefix 或 XTERVO_PREFIX 指定".to_string());
    }
    Ok(normalized)
}

fn normalize_absolute_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(_) => {}
        }
    }
    out
}

fn fetch_latest_release(cfg: &UpdateEnv, tmp: &TempDir) -> Result<(String, Version), String> {
    let api_url = cfg.api_url.as_deref().unwrap_or(DEFAULT_API_URL);
    validate_url(api_url)?;
    let api_path = tmp.path().join("release-api.json");
    curl_get(api_url, &api_path, MAX_API_BYTES, "release API", API_MAX_TIME_SECS)?;
    let bytes = fs::read(&api_path)
        .map_err(|e| format!("读取 release API 响应失败 {}：{e}", api_path.display()))?;
    parse_api_latest(&bytes)
}

#[derive(Debug, Clone)]
pub(crate) struct Version {
    core: Vec<u64>,
    pre: Vec<String>,
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let len = self.core.len().max(other.core.len());
        for i in 0..len {
            let left = self.core.get(i).copied().unwrap_or(0);
            let right = other.core.get(i).copied().unwrap_or(0);
            match left.cmp(&right) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (left, right) in self.pre.iter().zip(other.pre.iter()) {
                    let left_num = left.parse::<u64>().ok();
                    let right_num = right.parse::<u64>().ok();
                    let ord = match (left_num, right_num) {
                        (Some(a), Some(b)) => a.cmp(&b),
                        (Some(_), None) => Ordering::Less,
                        (None, Some(_)) => Ordering::Greater,
                        (None, None) => left.cmp(right),
                    };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        }
    }
}

pub(crate) fn parse_version(raw: &str) -> Result<Version, String> {
    if raw.is_empty() {
        return Err("版本号为空".to_string());
    }
    if !raw.is_ascii() {
        return Err("版本号包含非 ASCII 字符".to_string());
    }
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut core = Vec::new();
    let mut suffix_expected = false;
    loop {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err("版本号必须以数字段开始".to_string());
        }
        let part = &raw[start..i];
        let number = part
            .parse::<u64>()
            .map_err(|_| "版本号数字溢出".to_string())?;
        core.push(number);
        if i == bytes.len() {
            break;
        }
        if bytes[i] == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            i += 1;
            continue;
        }
        if bytes[i] == b'.' || bytes[i] == b'-' {
            i += 1;
            suffix_expected = true;
            break;
        }
        return Err("版本号包含非法字符".to_string());
    }
    if core.len() < 2 {
        return Err("版本号至少需要两段数字".to_string());
    }
    if suffix_expected && i >= bytes.len() {
        return Err("版本号后缀为空".to_string());
    }
    let mut pre = Vec::new();
    if i < bytes.len() {
        loop {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i == start {
                return Err("版本号后缀为空或包含非法字符".to_string());
            }
            pre.push(raw[start..i].to_string());
            if i == bytes.len() {
                break;
            }
            if bytes[i] == b'.' || bytes[i] == b'-' {
                i += 1;
                if i == bytes.len() {
                    return Err("版本号后缀以分隔符结尾".to_string());
                }
            } else {
                return Err("版本号后缀包含非法字符".to_string());
            }
        }
    }
    Ok(Version { core, pre })
}

fn version_from_tag(tag: &str) -> Result<(String, Version), String> {
    // Reject surrounding whitespace/control characters explicitly; a tag is
    // never trimmed into a valid version.
    if tag.is_empty() || tag.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(format!("release tag 不合法：{tag:?}"));
    }
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let parsed = parse_version(version)
        .map_err(|err| format!("release tag/version 不合法：{tag:?}（{err}）"))?;
    Ok((version.to_string(), parsed))
}

fn parse_api_latest(bytes: &[u8]) -> Result<(String, Version), String> {
    if bytes.is_empty() {
        return Err("release API 返回空内容".to_string());
    }
    if bytes.len() as u64 > MAX_API_BYTES {
        return Err("release API 响应过大，拒绝解析".to_string());
    }
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|e| format!("release API 返回的不是合法 JSON：{e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "release API 响应不是 JSON 对象".to_string())?;
    let tag = obj
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "release API 响应缺少字符串字段 tag_name".to_string())?;
    if let Some(assets) = obj.get("assets") {
        if !assets.is_null() {
            let list = assets
                .as_array()
                .ok_or_else(|| "release API 的 assets 不是数组".to_string())?;
            for asset in list {
                let name = asset
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "release API asset 缺少字符串字段 name".to_string())?;
                validate_asset_name(name)
                    .map_err(|err| format!("release API asset 名称不合法：{err}"))?;
            }
        }
    }
    version_from_tag(tag)
}

fn validate_asset_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 255 {
        return Err(format!("名称长度非法：{name:?}"));
    }
    if name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.bytes().any(|b| {
            !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        })
    {
        return Err(format!("包含不安全字符：{name:?}"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AssetNames {
    tarball: String,
}

fn asset_names(version: &str, arch: &str) -> Result<AssetNames, String> {
    parse_version(version)?;
    let tarball = format!("xtervo-{version}-linux-{arch}.tar.gz");
    validate_asset_name(&tarball)?;
    Ok(AssetNames { tarball })
}

fn candidate_bases(base: &str, version: &str) -> Result<Vec<String>, String> {
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        return Err("XTERVO_RELEASE_BASE_URL 为空".to_string());
    }
    let mut out = Vec::new();
    if base.contains("{version}") || base.contains("{tag}") {
        let rendered = base
            .replace("{version}", version)
            .replace("{tag}", &format!("v{version}"));
        validate_url(&rendered)?;
        out.push(rendered);
        return Ok(out);
    }
    let versioned_suffix = format!("/v{version}");
    let bare_suffix = format!("/{version}");
    if base.ends_with(&versioned_suffix) || base.ends_with(&bare_suffix) {
        validate_url(base)?;
        out.push(base.to_string());
    } else {
        let with_v = format!("{base}/v{version}");
        validate_url(&with_v)?;
        out.push(with_v);
        validate_url(base)?;
        out.push(base.to_string());
    }
    Ok(out)
}

fn validate_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("URL 为空".to_string());
    }
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b == b' ' || b == b'\t')
    {
        return Err(format!("URL 包含控制字符/空白：{url:?}"));
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("file://")
    {
        Ok(())
    } else {
        Err(format!(
            "不支持的 URL 协议（只允许 https/http/file）：{url}"
        ))
    }
}

fn parse_sha256sums(text: &str, asset: &str) -> Result<String, String> {
    if text.len() as u64 > MAX_SUMS_BYTES {
        return Err("SHA256SUMS 过大".to_string());
    }
    let mut expected: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            return Err(format!("SHA256SUMS 行格式非法：{line}"));
        };
        let name = name.strip_prefix('*').unwrap_or(name);
        if name != asset {
            continue;
        }
        if parts.next().is_some() {
            return Err(format!("SHA256SUMS 行格式非法：{line}"));
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("SHA256SUMS 里的校验值格式非法：{hash}"));
        }
        let hash = hash.to_ascii_lowercase();
        if let Some(previous) = &expected {
            if previous != &hash {
                return Err(format!("SHA256SUMS 中 {asset} 有多条冲突校验值"));
            }
        } else {
            expected = Some(hash);
        }
    }
    expected.ok_or_else(|| format!("SHA256SUMS 中没有 {asset}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("无法打开 {} 计算校验和：{e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

struct GpgKey {
    keyring: PathBuf,
}

fn prepare_gpg_key(cfg: &UpdateEnv, tmp: &TempDir) -> Result<Option<GpgKey>, String> {
    let raw = if let Some(file) = cfg.gpg_key_file.as_deref() {
        let path = Path::new(file);
        if !path.is_file() {
            return Err(format!("XTERVO_GPG_KEY_FILE 不是文件：{file}"));
        }
        let len = fs::metadata(path)
            .map_err(|e| format!("无法读取发布公钥文件 {file}：{e}"))?
            .len();
        if len == 0 {
            return Err(format!("发布公钥为空：{file}"));
        }
        if len > MAX_KEY_BYTES {
            return Err(format!("发布公钥文件过大：{file}（{len} 字节）"));
        }
        fs::read(path).map_err(|e| format!("读取发布公钥失败 {file}：{e}"))?
    } else if let Some(inline) = cfg.gpg_key.as_deref() {
        if inline.trim().is_empty() {
            return Err("XTERVO_GPG_KEY 为空".to_string());
        }
        if inline.len() as u64 > MAX_KEY_BYTES {
            return Err("XTERVO_GPG_KEY 过大".to_string());
        }
        inline.as_bytes().to_vec()
    } else {
        return Ok(None);
    };
    let binary = decode_public_key(&raw)?;
    let keyring = tmp.path().join("release-keyring.gpg");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options
        .open(&keyring)
        .map_err(|e| format!("无法写入临时公钥 keyring：{e}"))?;
    file.write_all(&binary)
        .map_err(|e| format!("写入临时公钥 keyring 失败：{e}"))?;
    file.sync_all().ok();
    Ok(Some(GpgKey { keyring }))
}

fn decode_public_key(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return Err("发布公钥为空".to_string());
    }
    if let Ok(text) = std::str::from_utf8(raw) {
        if text.contains("-----BEGIN PGP PUBLIC KEY BLOCK-----") {
            let mut in_block = false;
            let mut in_headers = false;
            let mut body = String::new();
            for line in text.lines() {
                let line = line.trim();
                if line == "-----BEGIN PGP PUBLIC KEY BLOCK-----" {
                    in_block = true;
                    in_headers = true;
                    continue;
                }
                if line == "-----END PGP PUBLIC KEY BLOCK-----" {
                    if !in_block {
                        return Err("发布公钥 armor 块未正确开始".to_string());
                    }
                    in_block = false;
                    break;
                }
                if !in_block {
                    continue;
                }
                if in_headers {
                    if line.is_empty() {
                        in_headers = false;
                    }
                    continue;
                }
                if line.is_empty() {
                    continue;
                }
                // Armor trailer is a checksum line like `=ABCD`; it is not
                // part of the base64 key body.
                if line.starts_with('=') {
                    continue;
                }
                body.push_str(line);
            }
            if in_block {
                return Err("发布公钥 armor 块缺少 END 标记".to_string());
            }
            let cleaned: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            if cleaned.is_empty() {
                return Err("发布公钥内容为空或格式非法".to_string());
            }
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(cleaned.as_bytes())
                .map_err(|e| format!("发布公钥 armoring 解码失败：{e}"))?;
            if decoded.is_empty() {
                return Err("发布公钥解码后为空".to_string());
            }
            return Ok(decoded);
        }
        if text.contains("-----BEGIN PGP") {
            return Err("发布公钥不是 PGP PUBLIC KEY BLOCK".to_string());
        }
    }
    Ok(raw.to_vec())
}

fn verify_gpgv(
    asc: &Path,
    sums: &Path,
    key: &GpgKey,
    homedir: &Path,
    expected_fingerprint: Option<&str>,
) -> Result<String, String> {
    let expected = if let Some(raw) = expected_fingerprint {
        let normalized: String = raw
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if normalized.len() != 40 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "XTERVO_GPG_FINGERPRINT 必须是 40 位十六进制指纹：{raw}"
            ));
        }
        Some(normalized)
    } else {
        None
    };
    let asc_meta = fs::metadata(asc).map_err(|e| format!("读取 SHA256SUMS.asc 失败：{e}"))?;
    if asc_meta.len() == 0 {
        return Err("SHA256SUMS.asc 为空，拒绝安装".to_string());
    }
    if asc_meta.len() > MAX_SIGNATURE_BYTES {
        return Err("SHA256SUMS.asc 过大，拒绝安装".to_string());
    }
    create_private_dir(homedir)?;
    let output = Command::new("gpgv")
        .arg("--homedir")
        .arg(homedir)
        .arg("--keyring")
        .arg(&key.keyring)
        .arg("--status-fd")
        .arg("1")
        .arg(asc)
        .arg(sums)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "已配置发布公钥，但找不到 gpgv；拒绝在未验签的情况下安装".to_string()
            } else {
                format!("运行 gpgv 失败：{e}")
            }
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail = stderr.trim();
        let detail = if detail.len() > 600 {
            format!("{}...", truncate_utf8(detail, 600))
        } else {
            detail.to_string()
        };
        return Err(format!(
            "SHA256SUMS 签名校验失败，拒绝安装{}",
            if detail.is_empty() {
                format!("（gpgv 退出码 {:?}）", output.status.code())
            } else {
                format!("：{detail}")
            }
        ));
    }
    let (signer, primary) = parse_valid_sig(&stdout);
    let signer = match signer {
        Some(signer) => signer,
        None => {
            if let Some(expected) = expected {
                return Err(format!(
                    "gpgv 返回成功但没有 VALIDSIG，无法验证指纹（期望 {expected}），拒绝安装"
                ));
            }
            // gpgv exit 0 is a valid signature. Real gpgv emits VALIDSIG with
            // --status-fd; minimal test doubles may not.
            return Ok("unknown".to_string());
        }
    };
    if let Some(expected) = expected {
        let signer_lower = signer.to_ascii_lowercase();
        let primary_lower = primary.as_deref().map(|p| p.to_ascii_lowercase());
        if expected != signer_lower && primary_lower.as_deref() != Some(expected.as_str()) {
            return Err(format!(
                "签名指纹不匹配，拒绝安装\n   期望：{expected}\n   签名：{signer_lower}\n   主钥：{}",
                primary_lower.as_deref().unwrap_or("（无）")
            ));
        }
    }
    Ok(signer)
}

fn parse_valid_sig(status: &str) -> (Option<String>, Option<String>) {
    for line in status.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("[GNUPG:] VALIDSIG ") else {
            continue;
        };
        let parts: Vec<&str> = rest.split_whitespace().collect();
        let Some(signer) = parts.first() else {
            continue;
        };
        if signer.len() != 40 || !signer.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let primary = parts
            .get(9)
            .filter(|p| p.len() == 40 && p.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|p| p.to_string());
        return (Some(signer.to_string()), primary);
    }
    (None, None)
}

fn curl_get(
    url: &str,
    out: &Path,
    max_bytes: u64,
    label: &str,
    max_time_secs: &str,
) -> Result<(), String> {
    validate_url(url)?;
    let lower = url.to_ascii_lowercase();
    let mut cmd = Command::new("curl");
    cmd.arg("-fsSL");
    if lower.starts_with("https://") {
        cmd.arg("--proto").arg("=https").arg("--proto-redir").arg("=https");
    } else if lower.starts_with("http://") {
        cmd.arg("--proto")
            .arg("=http,https")
            .arg("--proto-redir")
            .arg("=http,https");
    } else if lower.starts_with("file://") {
        cmd.arg("--proto").arg("=file").arg("--proto-redir").arg("=file");
    }
    let output = cmd
        .arg("--connect-timeout")
        .arg(CONNECT_TIMEOUT_SECS)
        .arg("--max-time")
        .arg(max_time_secs)
        .arg("--retry")
        .arg("2")
        .arg("--retry-delay")
        .arg("1")
        .arg("-o")
        .arg(out)
        .arg("--url")
        .arg(url)
        .output()
        .map_err(|e| format!("无法运行 curl（下载{label}）：{e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        let detail = if detail.len() > 600 {
            format!("{}...", truncate_utf8(detail, 600))
        } else {
            detail.to_string()
        };
        return Err(format!(
            "下载{label}失败（{url}）{}",
            if detail.is_empty() {
                format!("：curl 退出码 {:?}", output.status.code())
            } else {
                format!("：{detail}")
            }
        ));
    }
    let meta = fs::metadata(out).map_err(|e| format!("下载{label}后无法读取临时文件：{e}"))?;
    if meta.len() == 0 {
        return Err(format!("下载{label}为空（{url}）"));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "下载{label}超过大小上限：{} 字节 > {max_bytes}（{url}）",
            meta.len()
        ));
    }
    let _ = fs::set_permissions(out, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn read_text_limited(path: &Path, max_bytes: u64, label: &str) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取{label}失败：{e}"))?;
    if meta.len() > max_bytes {
        return Err(format!("{label} 超过大小上限：{} > {max_bytes}", meta.len()));
    }
    let bytes = fs::read(path).map_err(|e| format!("读取{label}失败：{e}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{label} 不是合法 UTF-8"))
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(dir)
        .map_err(|e| format!("创建目录失败 {}：{e}", dir.display()))?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let base = env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for attempt in 0..100u32 {
            let path = base.join(format!(
                "{prefix}-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&path) {
                Ok(()) => {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "无法创建临时目录 {}：{e}（TMPDIR 不可写？）",
                        path.display()
                    ))
                }
            }
        }
        Err("无法创建唯一临时目录".to_string())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn normalize_entry_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("发布包条目路径为空".to_string());
    }
    if raw.len() > 1024 {
        return Err("发布包条目路径过长".to_string());
    }
    if raw.contains('\\') || raw.contains('\0') {
        return Err(format!("发布包条目路径包含非法字符：{raw:?}"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("发布包包含绝对路径，拒绝解压：{raw:?}"));
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(format!("发布包包含不安全路径，拒绝解压：{raw:?}")),
        }
    }
    Ok(clean)
}

fn extract_tarball(
    tarball: &Path,
    dest: &Path,
    version: &str,
    arch: &str,
) -> Result<PathBuf, String> {
    let file = File::open(tarball)
        .map_err(|e| format!("打开发布包失败 {}：{e}", tarball.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive.set_preserve_permissions(false);
    let entries = archive
        .entries()
        .map_err(|e| format!("解析发布包 tar.gz 失败：{e}"))?;
    let mut total: u64 = 0;
    let mut count = 0usize;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("读取发布包条目失败：{e}"))?;
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(format!("发布包条目过多（超过 {MAX_ARCHIVE_ENTRIES}），拒绝解压"));
        }
        let entry_type = entry.header().entry_type();
        let archived_mode = entry.header().mode().unwrap_or(0o644);
        let path_bytes = entry.path_bytes();
        let raw_name = std::str::from_utf8(&path_bytes)
            .map_err(|_| "发布包条目名不是 UTF-8，拒绝解压".to_string())?
            .to_string();
        let rel = normalize_entry_path(&raw_name)?;
        if entry_type.is_dir() {
            if rel.as_os_str().is_empty() {
                continue;
            }
            let dir = dest.join(&rel);
            create_private_dir(&dir)?;
            continue;
        }
        if !entry_type.is_file() {
            return Err(format!(
                "发布包包含不支持的条目类型（符号链接/硬链接/设备等）：{raw_name:?}"
            ));
        }
        if rel.as_os_str().is_empty() {
            return Err("发布包文件条目路径为空".to_string());
        }
        let out = dest.join(&rel);
        if !out.starts_with(dest) {
            return Err(format!("发布包条目逃逸出临时目录：{raw_name:?}"));
        }
        if let Some(parent) = out.parent() {
            create_private_dir(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options
            .open(&out)
            .map_err(|e| format!("解压发布包文件失败 {}：{e}", out.display()))?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("读取发布包条目 {raw_name:?} 失败：{e}"))?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .ok_or_else(|| "发布包解压后过大，拒绝解压".to_string())?;
            if total > MAX_EXTRACTED_BYTES {
                return Err(format!(
                    "发布包解压后超过大小上限 {MAX_EXTRACTED_BYTES} 字节，拒绝解压"
                ));
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("写入解压文件失败 {}：{e}", out.display()))?;
        }
        let _ = file.sync_all();
        // Keep owner-only permissions while preserving an executable bit so a
        // payload-mode install.sh can detect `$SCRIPT_DIR/xtervo` and run its
        // smoke checks.
        let safe_mode = if archived_mode & 0o111 != 0 {
            0o700
        } else {
            0o600
        };
        let _ = fs::set_permissions(&out, fs::Permissions::from_mode(safe_mode));
    }
    let expected_rel = format!("xtervo-{version}-linux-{arch}");
    let expected_root = dest.join(&expected_rel);
    let root = if expected_root.is_dir() {
        expected_root
    } else if dest.join("install.sh").is_file() {
        dest.to_path_buf()
    } else {
        let mut candidate: Option<PathBuf> = None;
        if let Ok(entries) = fs::read_dir(dest) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("install.sh").is_file() {
                    if candidate.is_some() {
                        return Err("发布包里包含多个 install.sh，无法确定要执行哪一个".to_string());
                    }
                    candidate = Some(path);
                }
            }
        }
        candidate.ok_or_else(|| {
            format!(
                "发布包里找不到 install.sh（缺少 {expected_rel}/install.sh、根目录或单层目录内的 install.sh）"
            )
        })?
    };
    if !root.join("install.sh").is_file() {
        return Err(format!(
            "发布包里找不到 install.sh（{}）",
            root.join("install.sh").display()
        ));
    }
    Ok(root)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing_and_ordering() {
        let a = parse_version("0.7.3").unwrap();
        let b = parse_version("0.7.4").unwrap();
        assert!(b > a);
        assert_eq!(parse_version("0.7.3"), parse_version("0.7.3"));
        assert_eq!(parse_version("0.7"), parse_version("0.7.0"));
        assert!(parse_version("1.0.0") > parse_version("0.99.99"));
        assert!(parse_version("0.7.3-rc1") < parse_version("0.7.3"));
        assert!(parse_version("0.7.3-rc2") > parse_version("0.7.3-rc1"));
        assert!(parse_version("0.7.3-beta") < parse_version("0.7.3-rc1"));
        assert!(parse_version("0.7.3-alpha.1") < parse_version("0.7.3-alpha.2"));
        for bad in [
            "",
            "1",
            "v1.2.3",
            "1..2",
            "1.2.",
            "1.2-",
            "1.2--x",
            "1.2.3_rc1",
            "1.2.3+meta",
            "1.2.3 rc1",
            "1.2.3/evil",
            "1.2.3\n",
        ] {
            assert!(parse_version(bad).is_err(), "should reject {bad:?}");
        }
        let (v, parsed) = version_from_tag("v9.9.9-rc1").unwrap();
        assert_eq!(v, "9.9.9-rc1");
        assert_eq!(parsed, parse_version("9.9.9-rc1").unwrap());
        assert!(version_from_tag("../9.9.9").is_err());
        assert!(version_from_tag("v").is_err());
    }

    #[test]
    fn api_json_is_validated_and_never_trusts_asset_urls() {
        let ok = br#"{"tag_name":"v9.9.9","assets":[{"name":"xtervo-9.9.9-linux-x86_64.tar.gz","browser_download_url":"file:///evil"},{"name":"SHA256SUMS"}]}"#;
        let (version, parsed) = parse_api_latest(ok).unwrap();
        assert_eq!(version, "9.9.9");
        assert!(parsed > parse_version("0.7.3").unwrap());
        let minimal = br#"{"tag_name":"v9.9.9"}"#;
        assert_eq!(parse_api_latest(minimal).unwrap().0, "9.9.9");
        for bad in [
            &b""[..],
            &b"not json"[..],
            &b"[]"[..],
            &br#"{"tag_name":123}"#[..],
            &br#"{"tag_name":"../../evil"}"#[..],
            &br#"{"tag_name":"v9.9.9","assets":"nope"}"#[..],
            &br#"{"tag_name":"v9.9.9","assets":[{"name":"../evil"}]}"#[..],
            &br#"{"tag_name":"v9.9.9","assets":[{}]}"#[..],
        ] {
            assert!(parse_api_latest(bad).is_err(), "should reject {:?}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn asset_names_are_strict() {
        let names = asset_names("9.9.9", "x86_64").unwrap();
        assert_eq!(names.tarball, "xtervo-9.9.9-linux-x86_64.tar.gz");
        assert!(validate_asset_name(&names.tarball).is_ok());
        for bad in ["", "../x", "a/b", "a\\b", ".hidden", "a b", "a\nb"] {
            assert!(validate_asset_name(bad).is_err(), "should reject {bad:?}");
        }
        assert!(asset_names("../9.9.9", "x86_64").is_err());
    }

    #[test]
    fn candidate_release_bases_support_versioned_direct_and_placeholders() {
        let bases = candidate_bases("https://example.invalid/releases/download", "9.9.9").unwrap();
        assert_eq!(
            bases,
            vec![
                "https://example.invalid/releases/download/v9.9.9".to_string(),
                "https://example.invalid/releases/download".to_string()
            ]
        );
        let bases = candidate_bases("file:///tmp/release", "9.9.9").unwrap();
        assert_eq!(
            bases,
            vec![
                "file:///tmp/release/v9.9.9".to_string(),
                "file:///tmp/release".to_string()
            ]
        );
        let bases = candidate_bases("file:///tmp/release/v9.9.9/", "9.9.9").unwrap();
        assert_eq!(bases, vec!["file:///tmp/release/v9.9.9".to_string()]);
        let bases = candidate_bases("https://example.invalid/r/{version}", "9.9.9").unwrap();
        assert_eq!(bases, vec!["https://example.invalid/r/9.9.9".to_string()]);
        assert!(candidate_bases("ftp://example.invalid", "9.9.9").is_err());
    }

    #[test]
    fn sha256sums_parser_is_strict_for_target_asset() {
        let asset = "xtervo-9.9.9-linux-x86_64.tar.gz";
        let hash = "a".repeat(64);
        let text = format!("{}  other\n{} *{asset}\n", "b".repeat(64), hash);
        assert_eq!(parse_sha256sums(&text, asset).unwrap(), hash);
        assert_eq!(
            parse_sha256sums(&format!("{}  {asset}\n", "A".repeat(64)), asset).unwrap(),
            "a".repeat(64)
        );
        assert!(parse_sha256sums(&format!("{}  other\n", hash), asset).is_err());
        assert!(parse_sha256sums(&format!("nothex {asset}\n"), asset).is_err());
        assert!(
            parse_sha256sums(&format!("{hash}  {asset} extra\n"), asset).is_err()
        );
        assert!(parse_sha256sums(&format!("{hash}  {asset}\n{}  {asset}\n", "b".repeat(64)), asset)
            .is_err());
        assert!(parse_sha256sums("badline", asset).is_err());
    }

    #[test]
    fn armored_public_key_is_dearmored_for_gpgv() {
        let raw = b"not a key";
        assert_eq!(decode_public_key(raw).unwrap(), raw);
        let armored = "-----BEGIN PGP PUBLIC KEY BLOCK-----\nVersion: test\n\nmFxkYWJj\n=abcd\n-----END PGP PUBLIC KEY BLOCK-----\n";
        let decoded = decode_public_key(armored.as_bytes()).unwrap();
        assert_eq!(
            decoded,
            base64::engine::general_purpose::STANDARD
                .decode("mFxkYWJj")
                .unwrap()
        );
        assert!(decode_public_key(b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n").is_err());
        assert!(decode_public_key(
            b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n\n!!!!\n-----END PGP PUBLIC KEY BLOCK-----\n"
        )
        .is_err());
        assert!(decode_public_key(b"-----BEGIN PGP PRIVATE KEY BLOCK-----\nabc\n-----END PGP PRIVATE KEY BLOCK-----\n").is_err());
    }

    #[test]
    fn gpgv_validsig_parser_reads_signer_and_primary() {
        let status = "[GNUPG:] NEWSIG\n[GNUPG:] VALIDSIG B15A8BDB6819FB43D254A076526F21356DEAD648 2026-01-01 1767225600 0 4 0 1 10 00 AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n";
        let (signer, primary) = parse_valid_sig(status);
        assert_eq!(signer.as_deref(), Some("B15A8BDB6819FB43D254A076526F21356DEAD648"));
        assert_eq!(primary.as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
        assert_eq!(parse_valid_sig("[GNUPG:] GOODSIG x y"), (None, None));
    }

    #[test]
    fn extracts_safe_package_and_finds_install_script() {
        let dir = tempfile::tempdir().unwrap();
        let tarball = dir.path().join("release.tar.gz");
        let stage = dir.path().join("stage");
        let pkg = stage.join("xtervo-9.9.9-linux-x86_64");
        fs::create_dir_all(&pkg).unwrap();
        let script = pkg.join("install.sh");
        fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let tar_gz = File::create(&tarball).unwrap();
        let encoder = flate2::write::GzEncoder::new(tar_gz, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder.append_dir_all("xtervo-9.9.9-linux-x86_64", &pkg).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let dest = dir.path().join("extract");
        create_private_dir(&dest).unwrap();
        let root = extract_tarball(&tarball, &dest, "9.9.9", "x86_64").unwrap();
        assert_eq!(root, dest.join("xtervo-9.9.9-linux-x86_64"));
        let extracted = root.join("install.sh");
        assert!(extracted.is_file());
        let mode = fs::metadata(&extracted).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "executable payload mode {mode:o}");
    }

    #[test]
    fn extraction_rejects_path_traversal_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("extract");
        create_private_dir(&dest).unwrap();
        assert!(normalize_entry_path("../evil").is_err());
        assert!(normalize_entry_path("/etc/passwd").is_err());
        assert!(normalize_entry_path("a\\b").is_err());
        assert!(normalize_entry_path("./a/b").is_ok());

        // Build a raw tar.gz with `../evil` in the name field (tar::Builder
        // itself refuses to create traversal paths).
        let mut header = [0u8; 512];
        let name = b"../evil.txt";
        header[..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000003\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let checksum: u32 = header.iter().map(|b| *b as u32).sum();
        let checksum_str = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(checksum_str.as_bytes());
        let data = b"pwn\n";
        let mut tar = Vec::new();
        tar.extend_from_slice(&header);
        let mut block = [0u8; 512];
        block[..data.len()].copy_from_slice(data);
        tar.extend_from_slice(&block);
        tar.extend_from_slice(&[0u8; 1024]);
        let gz_path = dir.path().join("evil.tar.gz");
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&gz_path).unwrap(),
            flate2::Compression::default(),
        );
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap();
        let err = extract_tarball(&gz_path, &dest, "9.9.9", "x86_64").unwrap_err();
        assert!(err.contains("不安全") || err.contains("拒绝"), "{err}");
        assert!(!dir.path().join("evil.txt").exists());
    }

    #[test]
    fn prefix_resolution_rejects_root_and_uses_default() {
        assert!(resolve_prefix(Some(Path::new("/")), None).is_err());
        assert!(resolve_prefix(Some(Path::new("/tmp/../..")), None).is_err());
        assert_eq!(
            resolve_prefix(Some(Path::new("/tmp/a/../xtervo")), None).unwrap(),
            PathBuf::from("/tmp/xtervo")
        );
    }

    #[test]
    fn cli_parsing_keeps_normal_app_arguments_untouched() {
        assert_eq!(
            parse_update_cli(&["--window".to_string()]).unwrap(),
            None
        );
        assert_eq!(
            parse_update_cli(&["--check-update".to_string()]).unwrap(),
            Some(Cli {
                mode: Mode::Check,
                prefix: None
            })
        );
        assert_eq!(
            parse_update_cli(&[
                "--check-update".to_string(),
                "--install".to_string(),
                "--prefix".to_string(),
                "/tmp/x".to_string()
            ])
            .unwrap(),
            Some(Cli {
                mode: Mode::Install,
                prefix: Some(PathBuf::from("/tmp/x"))
            })
        );
        assert_eq!(
            parse_update_cli(&["--update".to_string(), "--prefix=/tmp/y".to_string()])
                .unwrap(),
            Some(Cli {
                mode: Mode::Install,
                prefix: Some(PathBuf::from("/tmp/y"))
            })
        );
        assert!(parse_update_cli(&[
            "--update".to_string(),
            "--bogus".to_string()
        ])
        .is_err());
    }
}
