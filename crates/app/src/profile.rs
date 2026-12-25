// SPDX-License-Identifier: GPL-3.0-only
//! 连接 Profile：名字 + 启动方式（当前只做 Local，SSH/Serial/Telnet 后续扩展）。
//!
//! 与 `config.rs` 同款策略：版本化、原子写、解析失败不覆盖用户文件。
//! 存到 `~/.config/xtervo/profiles.toml`（`XTERVO_PROFILES` 可覆盖，便于测试/多实例）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xtervo_core::CursorShape;

/// 当前 Profile 结构版本（v2 引入 kind 与连接字段）。
///
/// v2 的外观字段（font_size/theme/cursor_*/scrollback）是 **additive** 的：
/// 旧版程序读到新文件只会忽略不认识的键，因此不 bump 版本（bump 会让旧版
/// 把整个 profiles.toml 当成“未来版本”丢弃）。旧文件缺这些键时 serde
/// default 补 `None`（= 继承全局配置），v1 迁移路径保持不变。
pub const VERSION: u32 = 2;

/// Profile 允许的字号范围，与设置页/配置的 8–40 保持一致。
pub const MIN_FONT_SIZE: f32 = 8.0;
/// 见 [`MIN_FONT_SIZE`]。
pub const MAX_FONT_SIZE: f32 = 40.0;

fn default_serial_data_bits() -> u8 {
    8
}
fn default_serial_parity() -> String {
    "none".into()
}
fn default_serial_stop_bits() -> u8 {
    1
}
fn default_serial_flow() -> String {
    "none".into()
}
fn default_serial_dtr() -> bool {
    true
}
fn default_serial_rts() -> bool {
    true
}
fn default_serial_output() -> String {
    "text".into()
}
fn default_serial_newline() -> String {
    "none".into()
}
fn default_serial_input() -> String {
    "text".into()
}

/// 一个本地 Profile：决定新 Tab 用什么 shell / 参数 / 起始目录 / 环境变量。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// 稳定 ID（文件内唯一；删除后不复用）。
    pub id: u64,
    pub name: String,
    /// 自定义 Tab 标题（LOCAL-003）；`None` = 用 `name`。
    ///
    /// 只影响新开 Tab 的标题，不影响 Profile 的管理/默认项识别；会话快照
    /// 保存的是 Tab 标题本身，因此恢复后标题保持用户看到的样子。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 设置页分组名（SESS-001）；空串/空白 = 未分组（显示在最后）。
    ///
    /// additive 字段：旧 `profiles.toml` 没有该键时 serde 补空串，读盘不会因为
    /// 这个字段升级版本，也不会改写用户文件。分组只是管理视图，不影响启动参数。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// 连接意外结束时是否自动重连（仅 ssh/telnet/serial 有意义；默认关）。
    #[serde(default)]
    pub auto_reconnect: bool,
    /// 绑定到该 Profile 的快捷键（单段，形如 `ctrl+alt+1`）；空 = 不绑定。
    /// 必须带 ctrl/alt 之一，避免吞掉普通输入；非法值在 `validate` 里拒绝。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hotkey: String,
    /// `local` | `ssh` | `serial` | `telnet`（v1 没有该字段，迁移时补 local）。
    pub kind: String,
    // ---- local ----
    /// 空 = 用系统默认 shell。
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    // ---- ssh / telnet ----
    pub host: String,
    pub port: u16,
    pub user: String,
    /// `agent` | `key` | `password`（密码走 Vault，绝不写 profiles.toml）。
    pub auth: String,
    pub key_path: String,
    /// `auth=password` 时是否把密码保存到 Vault（默认 false；明文密码永不落 profiles.toml）。
    pub save_password: bool,
    /// `auth=key` 时是否把加密私钥的 passphrase 保存到 Vault（不落 profiles.toml）。
    #[serde(default)]
    pub save_key_passphrase: bool,
    /// 传给 ssh 的追加参数（如 -o UserKnownHostsFile=... / -o StrictHostKeyChecking=yes）。
    pub extra_args: Vec<String>,
    /// 本地端口转发，每项形如 `8080:localhost:80` → `ssh -L 8080:localhost:80`。
    pub local_forwards: Vec<String>,
    /// 远程端口转发，每项形如 `8080:localhost:80` → `ssh -R 8080:localhost:80`。
    pub remote_forwards: Vec<String>,
    /// 动态转发（SOCKS），每项形如 `1080` / `127.0.0.1:1080` → `ssh -D ...`。
    pub dynamic_forwards: Vec<String>,
    /// ProxyJump（跳板机），原样传给 `ssh -J`（如 `user@jump:2222`）；空 = 直连。
    ///
    /// 只存跳板串，不存密码；跳板机的认证交给系统 ssh（agent/key/交互均可）。
    pub proxy_jump: String,
    /// 是否请求 ssh agent forwarding（`ssh -A`）。
    pub agent_forward: bool,
    /// 可选算法列表（逗号分隔，OpenSSH `-o` 语法）；空 = 库/系统默认。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ciphers: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub macs: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kex_algorithms: String,
    /// ProxyCommand（系统 ssh `-o ProxyCommand=...`；native 回退系统 ssh）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_command: String,
    /// X11 forwarding（系统 ssh 路径用 `-X`；native 暂回退系统 ssh）。
    #[serde(default)]
    pub x11_forward: bool,
    /// Login Scripts（SSH-013）：连接 shell 后按顺序发送到**远端**的脚本行。
    ///
    /// 存原始文本行（格式见 `login_script` 模块），additive 字段；空 = 不执行。
    /// 命令只会发给远端 PTY，不在本地 shell 执行。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_scripts: Vec<String>,
    /// SSH 后端：空 = 旧路径（PTY 里跑系统 ssh）；`plugin` = 走
    /// `Backend::Plugin` 的 transport seam（官方 SSH 插件 POC）。
    ///
    /// 手写 `kind = "plugin-ssh"` 的 POC 配置在加载时会被归一化成
    /// `kind = "ssh"` + `transport = "plugin"`，两种写法等价。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub transport: String,
    // ---- serial ----
    pub serial_port: String,
    pub baud: u32,
    /// 5/6/7/8；默认 8。
    #[serde(default = "default_serial_data_bits")]
    pub data_bits: u8,
    /// none | even | odd；默认 none。
    #[serde(default = "default_serial_parity")]
    pub parity: String,
    /// 1 | 2；默认 1。
    #[serde(default = "default_serial_stop_bits")]
    pub stop_bits: u8,
    /// none | software | hardware；默认 none。
    #[serde(default = "default_serial_flow")]
    pub flow_control: String,
    /// 打开串口后是否立即拉高 DTR；默认 true。
    #[serde(default = "default_serial_dtr")]
    pub dtr: bool,
    /// 打开串口后是否立即拉高 RTS；默认 true。
    #[serde(default = "default_serial_rts")]
    pub rts: bool,
    /// 输出显示：text | hexdump。
    #[serde(default = "default_serial_output")]
    pub serial_output: String,
    /// 发送换行转换：none | lf | cr | crlf。
    #[serde(default = "default_serial_newline")]
    pub serial_newline: String,
    /// 输入模式：text | readline | byte | hex（默认 text）。
    ///
    /// 除 hex 外都原样发送（readline 不做本地行编辑）；hex 把键入的十六进制
    /// 字符解析成字节。additive 字段：旧文件缺省 = text。
    #[serde(default = "default_serial_input")]
    pub serial_input: String,
    /// 输出每行前缀 `[HH:MM:SS.mmm] `（SERIAL-010；默认关）。
    #[serde(default)]
    pub serial_timestamp: bool,
    // ---- 外观（None / 空 = 继承全局 Config；对所有 kind 生效）----
    /// 该 Profile 打开的 pane 使用的字号；`None` = 继承 `config.font_size`。
    pub font_size: Option<f32>,
    /// 主题 id（`auto` / 内置主题 id / `custom:<stem>`）；`None` = 继承
    /// `config.theme`。未知 id 在打开时回退当前全局主题（不改写 Profile）。
    pub theme: Option<String>,
    /// `block` | `underline` | `ibeam`；`None` = 继承 `config.cursor_shape`。
    pub cursor_shape: Option<String>,
    /// `on` | `off` | `system`；`None` = 继承 `config.cursor_blink`。
    pub cursor_blink: Option<String>,
    /// 历史缓冲行数；`None` = 继承 `config.scrollback` / `scrollback_unlimited`。
    pub scrollback: Option<usize>,
}

/// 校验一条本地转发规格：`本地端口:主机:端口`，端口 1–65535。
pub fn validate_forward(spec: &str) -> Result<(), String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() < 3 || parts.iter().any(|x| x.trim().is_empty()) {
        return Err(format!("端口转发格式应为 本地端口:主机:端口，实际: {spec}"));
    }
    if parts[0]
        .trim()
        .parse::<u16>()
        .map(|p| p == 0)
        .unwrap_or(true)
    {
        return Err(format!("端口转发的本地端口无效: {spec}"));
    }
    if parts[parts.len() - 1]
        .trim()
        .parse::<u16>()
        .map(|p| p == 0)
        .unwrap_or(true)
    {
        return Err(format!("端口转发的目标端口无效: {spec}"));
    }
    Ok(())
}

/// 支持的 Profile 类型（字符串值即配置里的 `kind`）。
pub const KINDS: [&str; 4] = ["local", "ssh", "serial", "telnet"];

/// SSH transport 后端标记：`transport = "plugin"` 走 `Backend::Plugin`。
pub const PLUGIN_TRANSPORT: &str = "plugin";

/// 校验远程转发规格：`[绑定地址:]端口:主机:端口`，端口 1–65535。
///
/// 与本地转发的区别是允许 OpenSSH 的可选绑定地址（4 段）；
/// 只做结构校验，主机名解析/权限错误交给 ssh 报。
pub fn validate_remote_forward(spec: &str) -> Result<(), String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if !(parts.len() == 3 || parts.len() == 4) || parts.iter().any(|x| x.trim().is_empty()) {
        return Err(format!(
            "远程转发格式应为 [绑定地址:]端口:主机:端口，实际: {spec}"
        ));
    }
    let port_index = if parts.len() == 4 { 1 } else { 0 };
    let hostport_index = parts.len() - 1;
    if parts[port_index]
        .trim()
        .parse::<u16>()
        .map(|p| p == 0)
        .unwrap_or(true)
    {
        return Err(format!("远程转发的本地端口无效: {spec}"));
    }
    if parts[hostport_index]
        .trim()
        .parse::<u16>()
        .map(|p| p == 0)
        .unwrap_or(true)
    {
        return Err(format!("远程转发的目标端口无效: {spec}"));
    }
    Ok(())
}

/// 校验动态转发（SOCKS）规格：`[绑定地址:]端口`。
pub fn validate_dynamic_forward(spec: &str) -> Result<(), String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if !(parts.len() == 1 || parts.len() == 2) || parts.iter().any(|x| x.trim().is_empty()) {
        return Err(format!("动态转发格式应为 [绑定地址:]端口，实际: {spec}"));
    }
    let port = parts[parts.len() - 1].trim();
    if port.parse::<u16>().map(|p| p == 0).unwrap_or(true) {
        return Err(format!("动态转发端口无效: {spec}"));
    }
    Ok(())
}

/// 校验 ProxyJump 串：非空、无空白、不能以 `-` 开头（防止被当成 ssh 选项）。
///
/// 用户/主机/端口的细节（`user@host:port`、IPv6、逗号多跳）交给 ssh 自己解析；
/// 这里只拦住一定会破坏命令行的输入。
pub fn validate_proxy_jump(spec: &str) -> Result<(), String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(());
    }
    if spec.chars().any(char::is_whitespace) {
        return Err(format!("ProxyJump 不能包含空白: {spec}"));
    }
    if spec.starts_with('-') {
        return Err(format!("ProxyJump 不能以 - 开头: {spec}"));
    }
    Ok(())
}

/// 校验“起始目录”是否真的可用（LOCAL-003 表单测试按钮）。
///
/// 只做本地文件系统检查：展开 `~`、确认是目录、返回规范化路径。空串表示
/// 继承 shell 默认目录，但测试按钮需要用户明确输入才有意义，故空串报错。
/// 不做 canonicalize：符号链接指向的目录也是用户会 cd 进去的目录。
pub fn test_start_dir(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("起始目录为空（留空 = 用 shell 默认目录）".into());
    }
    let path = crate::config::expand_tilde(raw);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Ok(path),
        Ok(_) => Err(format!("{} 不是目录", path.display())),
        Err(e) => Err(format!("无法访问 {}: {e}", path.display())),
    }
}

/// 光标形状是否是可识别的别名（与 [`CursorShape::from_name`] 的接受集合同步）。
fn known_cursor_shape(name: &str) -> bool {
    matches!(
        name.trim()
            .to_ascii_lowercase()
            .replace(['_', ' '], "-")
            .as_str(),
        "block"
            | "underline"
            | "under-line"
            | "ibeam"
            | "i-beam"
            | "beam"
            | "bar"
            | "hollow-block"
            | "hollow"
            | "hidden"
            | "none"
    )
}

pub fn default_kind() -> String {
    "local".to_string()
}

/// 按搜索框输入过滤 Profile，返回命中项在 store 里的原始下标（保持列表顺序）。
///
/// 规则：空查询（含全空白）返回全部；否则对 `name` / `host` / `kind` 做
/// **大小写不敏感**的子串匹配。返回下标而不是克隆，面板点击时仍能定位到
/// 唯一的 Profile（即使过滤后列表顺序/数量变化）。
///
/// SESS-001：分组名也参与匹配（搜 "work" 能直接找到 work 组里的 Profile），
/// 这是对 name/host/kind 的 additive 扩展，原有三种匹配语义不变。
pub fn filter_indices(profiles: &[Profile], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return (0..profiles.len()).collect();
    }
    profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.name.to_lowercase().contains(&needle)
                || p.host.to_lowercase().contains(&needle)
                || p.kind.to_lowercase().contains(&needle)
                || p.effective_group()
                    .is_some_and(|g| g.to_lowercase().contains(&needle))
        })
        .map(|(i, _)| i)
        .collect()
}

/// 设置页的一个分组桶：`name = None` 表示未分组（永远排在最后）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupBucket {
    pub name: Option<String>,
    pub indices: Vec<usize>,
}

/// 把（已过滤的）Profile 按 `group` 分桶，供设置页画分组标题/折叠。
///
/// - 命名分组按名字 **大小写不敏感** 排序（同名大小写不同仍算两个组，
///   因为用户可能有意区分；排序时用原字符串打破平局）；
/// - 未分组（空/空白 group）固定最后，保持 store 顺序；
/// - 组内保持 store 顺序；
/// - 过滤后为空的组不产生标题行。
pub fn grouped_indices(profiles: &[Profile], query: &str) -> Vec<GroupBucket> {
    let filtered = filter_indices(profiles, query);
    let mut named: Vec<(String, Vec<usize>)> = Vec::new();
    let mut ungrouped: Vec<usize> = Vec::new();
    for i in filtered {
        match profiles.get(i).and_then(Profile::effective_group) {
            Some(name) => {
                if let Some((_, indices)) = named.iter_mut().find(|(n, _)| n == name) {
                    indices.push(i);
                } else {
                    named.push((name.to_string(), vec![i]));
                }
            }
            None => ungrouped.push(i),
        }
    }
    named.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut out: Vec<GroupBucket> = named
        .into_iter()
        .map(|(name, indices)| GroupBucket {
            name: Some(name),
            indices,
        })
        .collect();
    if !ungrouped.is_empty() {
        out.push(GroupBucket {
            name: None,
            indices: ungrouped,
        });
    }
    out
}

/// 复制 Profile 时生成不冲突的名字：`原名 (copy 1)`、`原名 (copy 2)`……
pub fn duplicate_name(base: &str, profiles: &[Profile]) -> String {
    let base = base.trim();
    let mut n = 1u64;
    loop {
        let candidate = format!("{base} (copy {n})");
        if !profiles.iter().any(|p| p.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            title: None,
            group: String::new(),
            auto_reconnect: false,
            hotkey: String::new(),
            kind: default_kind(),
            shell: String::new(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            host: String::new(),
            port: 22,
            user: String::new(),
            auth: "agent".to_string(),
            key_path: String::new(),
            save_password: false,
            save_key_passphrase: false,
            extra_args: Vec::new(),
            local_forwards: Vec::new(),
            remote_forwards: Vec::new(),
            dynamic_forwards: Vec::new(),
            proxy_jump: String::new(),
            agent_forward: false,
            x11_forward: false,
            ciphers: String::new(),
            macs: String::new(),
            kex_algorithms: String::new(),
            proxy_command: String::new(),
            login_scripts: Vec::new(),
            transport: String::new(),
            serial_port: String::new(),
            baud: 115200,
            data_bits: 8,
            parity: "none".into(),
            stop_bits: 1,
            flow_control: "none".into(),
            dtr: true,
            rts: true,
            serial_output: "text".into(),
            serial_newline: "none".into(),
            serial_input: "text".into(),
            serial_timestamp: false,
            font_size: None,
            theme: None,
            cursor_shape: None,
            cursor_blink: None,
            scrollback: None,
        }
    }
}

impl Profile {
    /// 归一化分组名：去首尾空白；空串 = 未分组。
    ///
    /// 分组只是展示/管理维度，不影响启动参数，因此读盘时静默 trim 即可，
    /// 不需要像端口/字号那样把用户文件判为坏文件。
    pub fn normalize_group(&mut self) {
        self.group = self.group.trim().to_string();
    }

    /// 有效分组名；空白视为未分组（`None`）。
    pub fn effective_group(&self) -> Option<&str> {
        let group = self.group.trim();
        (!group.is_empty()).then_some(group)
    }

    /// 归一化外观字段：去空白、空串 → `None`（继承全局）、字号夹取到 8–40。
    ///
    /// 校验失败的原始值（例如 `font_size = 0`）会在 [`Profile::validate`] 里被
    /// 拒绝；这里只做“读盘后恢复到可运行状态”的兜底，不静默改写用户文件。
    pub fn normalize_appearance(&mut self) {
        self.title = self
            .title
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.font_size = self
            .font_size
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| {
                let clamped = v.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                (clamped * 10.0).round() / 10.0
            });
        self.theme = self
            .theme
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.cursor_shape = self
            .cursor_shape
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.cursor_blink = self
            .cursor_blink
            .take()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        self.scrollback = self.scrollback.filter(|n| *n > 0);
    }

    /// SSH 是否走 `Backend::Plugin` transport seam（官方 SSH 插件 POC）。
    ///
    /// `transport = "plugin"` 是主开关；`kind = "plugin-ssh"` 只是手写配置的
    /// 兼容写法（加载时由 [`Self::normalize_plugin_kind`] 归一化）。
    pub fn is_plugin_ssh(&self) -> bool {
        self.kind == "ssh" && self.transport.trim().eq_ignore_ascii_case(PLUGIN_TRANSPORT)
    }

    /// SSH 是否走进程内 russh：默认（空 transport）就是 native；
    /// `transport = "system"` 保留系统 ssh，`plugin` 是旧 sidecar POC。
    pub fn is_native_ssh(&self) -> bool {
        self.kind == "ssh"
            && (self.transport.trim().is_empty()
                || self.transport.trim().eq_ignore_ascii_case("native"))
    }

    /// 串口是否走进程内 serialport：默认 native；`transport = "socat"` 保留旧桥接。
    pub fn is_native_serial(&self) -> bool {
        self.kind == "serial" && !self.transport.trim().eq_ignore_ascii_case("socat")
    }

    /// 把旧式 `kind = "plugin-ssh"` 归一化成 `kind = "ssh"` + `transport = "plugin"`。
    ///
    /// 只在内存里转换，不改写用户文件（v2 的 `transport` 字段是 additive 的）。
    pub fn normalize_plugin_kind(&mut self) {
        if self.kind.trim().eq_ignore_ascii_case("plugin-ssh") {
            self.kind = "ssh".to_string();
            self.transport = PLUGIN_TRANSPORT.to_string();
        } else if self.kind == "ssh" && !self.transport.trim().is_empty() {
            self.transport = self.transport.trim().to_ascii_lowercase();
        }
    }

    /// 新开 Tab 使用的标题：自定义标题优先，否则 Profile 名。
    pub fn effective_title(&self) -> &str {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.name.as_str())
    }

    /// 有效字号；`None` = 继承全局 `config.font_size`。
    pub fn effective_font_size(&self) -> Option<f32> {
        self.font_size
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE))
    }

    /// 有效主题 id；空串/空白视为继承全局。
    pub fn effective_theme(&self) -> Option<&str> {
        self.theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// 有效光标形状；未知别名按 [`CursorShape::from_name`] 回退 block。
    pub fn effective_cursor_shape(&self) -> Option<CursorShape> {
        self.effective_cursor_shape_name()
            .map(CursorShape::from_name)
    }

    /// 规范化后的光标形状名（供 UI/测试展示）。
    pub fn effective_cursor_shape_name(&self) -> Option<&str> {
        self.cursor_shape
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// 有效光标闪烁：`Some(true)` 闪、`Some(false)` 不闪、`None` 继承全局。
    /// `system` 表示交给全局配置（等同 `None`）。
    pub fn effective_cursor_blink(&self) -> Option<bool> {
        match self
            .cursor_blink
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("on" | "true" | "yes" | "1") => Some(true),
            Some("off" | "false" | "no" | "0") => Some(false),
            _ => None,
        }
    }

    /// 有效 scrollback 行数；`None` = 继承全局（含 unlimited 语义）。
    pub fn effective_scrollback(&self) -> Option<usize> {
        self.scrollback.filter(|n| *n > 0)
    }

    /// SSH 启动命令：用系统 `ssh` 客户端跑在 PTY 里（原生 russh 引擎后续再做）。
    ///
    /// 参数顺序：`[-i key] [-o password-only...] [-A] [-J jump] -p port [-l user]
    /// [-L ...] [-R ...] [-D ...] [extra] host`，与 OpenSSH 用法一致。
    pub fn ssh_command(&self) -> (String, Vec<String>) {
        let mut args = Vec::new();
        if self.auth == "key" && !self.key_path.trim().is_empty() {
            args.push("-i".to_string());
            args.push(
                crate::config::expand_tilde(self.key_path.trim())
                    .display()
                    .to_string(),
            );
        }
        if self.auth == "password" {
            // auth=password 的语义是「只用密码」：不能让 agent/密钥先认证成功，否则
            // Vault 密码与 askpass 永远不会被触发（服务器接受任意公钥时表现为
            // 服务端看不到 password auth、askpass 从未被调用）。
            // keyboard-interactive 放在 password 之后，兼容只提供 PAM kbd-int 的服务器；
            // KbdInteractiveAuthentication 显式打开，避免用户 ssh_config 里关掉后
            // 只提供 kbd-int 的服务器直接认证失败。
            args.push("-o".to_string());
            args.push("PubkeyAuthentication=no".to_string());
            args.push("-o".to_string());
            args.push("PreferredAuthentications=password,keyboard-interactive".to_string());
            args.push("-o".to_string());
            args.push("KbdInteractiveAuthentication=yes".to_string());
        }
        if self.agent_forward {
            args.push("-A".to_string());
        }
        if self.x11_forward {
            args.push("-X".to_string());
        }
        if !self.proxy_jump.trim().is_empty() {
            args.push("-J".to_string());
            args.push(self.proxy_jump.trim().to_string());
        }
        args.push("-p".to_string());
        args.push(self.port.max(1).to_string());
        if !self.user.trim().is_empty() {
            args.push("-l".to_string());
            args.push(self.user.trim().to_string());
        }
        for f in &self.local_forwards {
            args.push("-L".to_string());
            args.push(f.clone());
        }
        for f in &self.remote_forwards {
            args.push("-R".to_string());
            args.push(f.clone());
        }
        for f in &self.dynamic_forwards {
            args.push("-D".to_string());
            args.push(f.clone());
        }
        if !self.ciphers.trim().is_empty() {
            args.push("-o".into());
            args.push(format!("Ciphers={}", self.ciphers.trim()));
        }
        if !self.macs.trim().is_empty() {
            args.push("-o".into());
            args.push(format!("MACs={}", self.macs.trim()));
        }
        if !self.kex_algorithms.trim().is_empty() {
            args.push("-o".into());
            args.push(format!("KexAlgorithms={}", self.kex_algorithms.trim()));
        }
        if !self.proxy_command.trim().is_empty() {
            args.push("-o".into());
            args.push(format!("ProxyCommand={}", self.proxy_command.trim()));
        }
        args.extend(
            self.extra_args
                .iter()
                .filter(|a| !a.trim().is_empty())
                .cloned(),
        );
        args.push(self.host.trim().to_string());
        ("ssh".to_string(), args)
    }

    /// Telnet 启动命令（系统 telnet 客户端）。
    pub fn telnet_command(&self) -> (String, Vec<String>) {
        (
            "telnet".to_string(),
            vec![self.host.trim().to_string(), self.port.max(1).to_string()],
        )
    }

    /// Serial 启动命令（socat 把 PTY 和串口设备桥起来；没有 socat 时启动会失败并提示）。
    pub fn serial_command(&self) -> (String, Vec<String>) {
        let dev = self.serial_port.trim();
        let baud = self.baud.max(1);
        (
            "socat".to_string(),
            vec![
                "-,raw,echo=0".to_string(),
                format!("{dev},raw,echo=0,b{baud}"),
            ],
        )
    }

    /// 按类型校验必填项（本地 Profile 几乎不校验，SSH/Serial 必须有目标）。
    /// 第 `attempt` 次自动重连的等待时间；超过 `MAX_RECONNECT_ATTEMPTS` 返回
    /// `None`（停止重连）。纯函数，便于单测；调用方负责真正调度定时器。
    pub fn reconnect_delay(attempt: u32) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs(match attempt {
            0 | 1 => 2,
            2 => 5,
            3 => 10,
            _ => return None,
        }))
    }

    /// 解析绑定的快捷键；空串或非法值返回 `None`（非法值另由 `validate` 拒绝）。
    ///
    /// 只接受单段 chord：Profile 热键要能一次按键直接开 Tab，不做 multi-chord。
    pub fn hotkey_chord(&self) -> Option<crate::commands::Chord> {
        let text = self.hotkey.trim();
        if text.is_empty() {
            return None;
        }
        crate::commands::Chord::parse(text).ok()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.hotkey.trim().is_empty() {
            let chord = self
                .hotkey_chord()
                .ok_or_else(|| format!("非法快捷键: {}", self.hotkey))?;
            if !(chord.mods.ctrl || chord.mods.alt) {
                return Err(format!(
                    "快捷键必须包含 Ctrl 或 Alt，避免吞掉普通输入: {}",
                    self.hotkey
                ));
            }
        }
        if !KINDS.contains(&self.kind.as_str()) {
            return Err(format!("未知 Profile 类型: {}", self.kind));
        }
        // 外观是可选项，但显式写下的值必须可解释；空串/None = 继承全局。
        if let Some(size) = self.font_size {
            if !size.is_finite() || !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size) {
                return Err(format!(
                    "字号必须在 {MIN_FONT_SIZE:.0}–{MAX_FONT_SIZE:.0} 之间，实际: {size}"
                ));
            }
        }
        if let Some(shape) = &self.cursor_shape {
            if !shape.trim().is_empty() && !known_cursor_shape(shape) {
                return Err(format!("未知光标形状: {shape}（block/underline/ibeam）"));
            }
        }
        if let Some(blink) = &self.cursor_blink {
            let key = blink.trim().to_ascii_lowercase();
            if !key.is_empty() && !matches!(key.as_str(), "on" | "off" | "system") {
                return Err(format!("未知光标闪烁值: {blink}（on/off/system）"));
            }
        }
        if self.scrollback == Some(0) {
            return Err("Profile scrollback 必须大于 0（留空 = 继承全局）".into());
        }
        match self.kind.as_str() {
            "ssh" => {
                if self.host.trim().is_empty() {
                    return Err("SSH 主机不能为空".into());
                }
                if self.port == 0 {
                    return Err("SSH 端口必须在 1-65535".into());
                }
                if self.user.trim().is_empty() {
                    return Err("SSH 用户名不能为空".into());
                }
                if !["agent", "key", "password"].contains(&self.auth.as_str()) {
                    return Err(format!("未知认证方式: {}", self.auth));
                }
                if self.auth == "key" && self.key_path.trim().is_empty() {
                    return Err("选择 key 认证时必须填私钥路径".into());
                }
                for (name, value) in [
                    ("Ciphers", &self.ciphers),
                    ("MACs", &self.macs),
                    ("KexAlgorithms", &self.kex_algorithms),
                    ("ProxyCommand", &self.proxy_command),
                ] {
                    if value
                        .chars()
                        .any(|c| c.is_control() || c == '\n' || c == '\r')
                    {
                        return Err(format!("{name} 不能包含换行/控制字符"));
                    }
                }
                for f in &self.local_forwards {
                    validate_forward(f)?;
                }
                for f in &self.remote_forwards {
                    validate_remote_forward(f)?;
                }
                for f in &self.dynamic_forwards {
                    validate_dynamic_forward(f)?;
                }
                crate::login_script::parse_lines(&self.login_scripts)?;
                validate_proxy_jump(&self.proxy_jump)?;
                let jump_disabled = self.proxy_jump.trim().is_empty()
                    || self.proxy_jump.trim().eq_ignore_ascii_case("none");
                if !jump_disabled && !self.proxy_command.trim().is_empty() {
                    return Err("ProxyJump 与 ProxyCommand 只能二选一".into());
                }
                let transport = self.transport.trim();
                if !transport.is_empty()
                    && !transport.eq_ignore_ascii_case(PLUGIN_TRANSPORT)
                    && !transport.eq_ignore_ascii_case("native")
                    && !transport.eq_ignore_ascii_case("system")
                {
                    return Err(format!(
                        "未知 SSH 后端: {}（只支持空/native = russh，system = 系统 ssh，plugin = sidecar）",
                        self.transport
                    ));
                }
            }
            "serial" => {
                if self.serial_port.trim().is_empty() {
                    return Err("串口设备不能为空".into());
                }
                if self.baud == 0 {
                    return Err("波特率必须大于 0".into());
                }
                if !(5..=8).contains(&self.data_bits) {
                    return Err(format!("数据位必须是 5-8，实际 {}", self.data_bits));
                }
                if !["none", "even", "odd"].contains(&self.parity.as_str()) {
                    return Err(format!("校验位必须是 none/even/odd，实际 {}", self.parity));
                }
                if self.stop_bits != 1 && self.stop_bits != 2 {
                    return Err(format!("停止位必须是 1 或 2，实际 {}", self.stop_bits));
                }
                if !["none", "software", "hardware"].contains(&self.flow_control.as_str()) {
                    return Err(format!(
                        "流控必须是 none/software/hardware，实际 {}",
                        self.flow_control
                    ));
                }
                if !["text", "hexdump"].contains(&self.serial_output.as_str()) {
                    return Err(format!(
                        "串口输出模式必须是 text/hexdump，实际 {}",
                        self.serial_output
                    ));
                }
                if !["none", "lf", "cr", "crlf"].contains(&self.serial_newline.as_str()) {
                    return Err(format!(
                        "串口换行转换必须是 none/lf/cr/crlf，实际 {}",
                        self.serial_newline
                    ));
                }
                if !["text", "readline", "byte", "hex"].contains(&self.serial_input.as_str()) {
                    return Err(format!(
                        "串口输入模式必须是 text/readline/byte/hex，实际 {}",
                        self.serial_input
                    ));
                }
                if !self.transport.trim().is_empty()
                    && !self.transport.trim().eq_ignore_ascii_case("native")
                    && !self.transport.trim().eq_ignore_ascii_case("socat")
                {
                    return Err(format!(
                        "未知串口后端: {}（只支持空/native = serialport，或 socat）",
                        self.transport
                    ));
                }
            }
            "telnet" => {
                if self.host.trim().is_empty() {
                    return Err("Telnet 主机不能为空".into());
                }
                if self.port == 0 {
                    return Err("Telnet 端口必须在 1-65535".into());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Profile 集合。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileStore {
    pub version: u32,
    pub profiles: Vec<Profile>,
    /// 下一个可用 ID（持久化，避免重启后复用已删除的 ID）。
    pub next_id: u64,
    /// 加载失败（损坏/未来版本/读错误）时记录；此状态禁止覆盖原文件。
    #[serde(skip)]
    pub load_error: Option<String>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            version: VERSION,
            profiles: Vec::new(),
            next_id: 1,
            load_error: None,
        }
    }
}

/// `profiles.toml` + v1 → `profiles.toml.v1.bak`。
fn backup_path(path: &Path, from: u32) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    path.with_file_name(format!("{name}.v{from}.bak"))
}

impl ProfileStore {
    pub fn path() -> PathBuf {
        if let Ok(p) = std::env::var("XTERVO_PROFILES") {
            return PathBuf::from(p);
        }
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config")
            });
        base.join("xtervo").join("profiles.toml")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                let msg = format!("读取 {} 失败: {e}", path.display());
                eprintln!("[profile] {msg}；本次空列表，保存被拒绝以保护原文件");
                return Self {
                    load_error: Some(msg),
                    ..Self::default()
                };
            }
        };
        let mut store: ProfileStore = match toml::from_str(&text) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("解析 {} 失败: {e}", path.display());
                eprintln!("[profile] {msg}；本次空列表，保存被拒绝以保护原文件");
                return Self {
                    load_error: Some(msg),
                    ..Self::default()
                };
            }
        };
        if store.version > VERSION {
            let msg = format!(
                "{} 版本 v{} 比程序新（v{VERSION}）",
                path.display(),
                store.version
            );
            eprintln!("[profile] {msg}；忽略并拒绝覆盖");
            return Self {
                load_error: Some(msg),
                ..Self::default()
            };
        }
        if store.version < VERSION {
            let from = store.version;
            // 与 config.rs 一致：迁移前留一份原文件，回滚/排障时可直接恢复。
            let backup = backup_path(path, from);
            match std::fs::copy(path, &backup) {
                Ok(_) => eprintln!(
                    "[profile] 迁移 v{from} → v{VERSION} 前已备份 {}",
                    backup.display()
                ),
                Err(e) => eprintln!("[profile] 备份失败（继续迁移）: {e}"),
            }
            // v1 没有 kind 字段：serde default 已补成 local，这里补版本并写回
            for p in &mut store.profiles {
                // 先归一化 `plugin-ssh`，否则下一步会把它当成未知 kind 丢掉。
                p.normalize_plugin_kind();
                p.normalize_group();
                if !KINDS.contains(&p.kind.as_str()) {
                    p.kind = default_kind();
                }
                p.normalize_appearance();
            }
            store.version = VERSION;
            store.fix_ids();
            store.save_to(path);
            eprintln!("[profile] 已迁移到 v{VERSION}");
            return store;
        }
        // 外观字段是 additive 的：旧 v2 文件缺字段 -> None（继承全局）；
        // 手写文件里的空串/越界字号在内存里归一，不改写原文件。
        for p in &mut store.profiles {
            p.normalize_plugin_kind();
            p.normalize_group();
            p.normalize_appearance();
        }
        store.fix_ids();
        store
    }

    pub fn save(&self) {
        if let Err(e) = self.save_checked() {
            eprintln!("[profile] 保存失败: {e}");
        }
    }

    /// 导出前检查加载状态；损坏/未来版本库不能把空列表导出覆盖真实文件。
    pub fn export_bundle_checked(&self) -> Result<String, String> {
        if let Some(error) = &self.load_error {
            return Err(format!("Profile 库加载失败，拒绝导出: {error}"));
        }
        export_bundle(self)
    }

    /// 保存并返回错误；调用方（Profile 表单）用它避免“保存失败却关窗/启动”。
    pub fn save_checked(&self) -> Result<(), String> {
        self.save_to_checked(&Self::path())
    }

    pub fn save_to(&self, path: &Path) {
        if let Err(e) = self.save_to_checked(path) {
            eprintln!("[profile] 保存失败: {e}");
        }
    }

    pub fn save_to_checked(&self, path: &Path) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(format!(
                "Profile 库加载失败，拒绝覆盖原文件（{error}）；请先修复或移走原文件"
            ));
        }
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("创建 {} 失败: {e}", dir.display()))?;
            }
        }
        let text = toml::to_string_pretty(self).map_err(|e| format!("序列化失败: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("写入 {} 失败: {e}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("替换 {} 失败: {e}", path.display()));
        }
        Ok(())
    }

    /// 新增 Profile（同名或空名拒绝），返回新 ID。
    pub fn add(&mut self, mut profile: Profile) -> Result<u64, String> {
        let name = profile.name.trim().to_string();
        if name.is_empty() {
            return Err("名字不能为空".into());
        }
        if self.profiles.iter().any(|p| p.name == name) {
            return Err(format!("已存在同名 Profile: {name}"));
        }
        profile.normalize_group();
        profile.validate()?;
        profile.normalize_appearance();
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        profile.id = id;
        profile.name = name;
        self.profiles.push(profile);
        Ok(id)
    }

    /// 更新已有 Profile（保留 ID；名字不能与其他 Profile 冲突）。
    pub fn update(&mut self, id: u64, mut updated: Profile) -> Result<(), String> {
        let name = updated.name.trim().to_string();
        if name.is_empty() {
            return Err("名字不能为空".into());
        }
        if self.profiles.iter().any(|p| p.id != id && p.name == name) {
            return Err(format!("已存在同名 Profile: {name}"));
        }
        updated.id = id;
        updated.name = name;
        updated.normalize_group();
        updated.validate()?;
        updated.normalize_appearance();
        let slot = self
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or("Profile 不存在")?;
        *slot = updated;
        Ok(())
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        self.profiles.len() != before
    }

    pub fn get(&self, id: u64) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// 解析默认 Profile 的 store 下标：`id == 0`（未设置）或 ID 已失效时返回 `None`，
    /// 调用方据此回退到系统默认 shell（绝不因为坏配置拒绝开新 Tab）。
    pub fn default_index(&self, id: u64) -> Option<usize> {
        if id == 0 {
            return None;
        }
        self.profiles.iter().position(|p| p.id == id)
    }

    /// 复制一条 Profile：字段全量克隆、名字按 `duplicate_name` 去重、ID 重新分配。
    /// 调用方负责 `save()` 落盘。
    pub fn duplicate(&mut self, id: u64) -> Result<u64, String> {
        let mut copy = self.get(id).cloned().ok_or("Profile 不存在")?;
        copy.name = duplicate_name(&copy.name, &self.profiles);
        self.add(copy)
    }

    /// 把 ID 修正成唯一且 < next_id（手改文件后也不至于开新 Tab 全撞一个 ID）。
    fn fix_ids(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let mut max_id = 0;
        for p in &mut self.profiles {
            while p.id == 0 || !seen.insert(p.id) {
                p.id = max_id + 1;
                max_id = p.id;
            }
            max_id = max_id.max(p.id);
        }
        self.next_id = self.next_id.max(max_id + 1).max(1);
        self.version = VERSION;
    }
}

// ---------------------------------------------------------------- 自有导入/导出格式

/// 自有 Profile 交换格式的标识（写在导出文件 `format` 字段）。
pub const BUNDLE_FORMAT: &str = "xtervo.profiles";
/// 自有交换格式版本；导入只接受 1..=BUNDLE_VERSION，未来版本明确拒绝。
pub const BUNDLE_VERSION: u32 = 1;

/// 导出文件里对 Vault 凭据的 **引用**（绝不含密码/密文）。
///
/// Vault 明文密码从不出现在 `profiles.toml`，也不会出现在导出文件里；
/// 这里只标注“该 Profile 曾经有密码保存在本机 Vault”，导入方需要重新输入。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRef {
    /// 导出时该 Profile 的本地 ID（导入后会重新分配，仅用于对照）。
    pub profile_id: u64,
    pub profile: String,
    /// 固定 `password`（当前唯一需要 Vault 的字段）。
    pub field: String,
    /// 在本机 `vault.enc` 中的键：JSON map 的 profile_id。
    pub vault_key: String,
    /// 永远 false：导出文件不含任何明文/密文凭据。
    pub exported: bool,
}

impl VaultRef {
    fn new(profile: &Profile) -> Self {
        Self {
            profile_id: profile.id,
            profile: profile.name.clone(),
            field: "password".to_string(),
            vault_key: format!("profile:{}", profile.id),
            exported: false,
        }
    }
}

/// 自有 Profile 交换文件（TOML）。
///
/// 只包含 Profile 本身 + Vault 引用说明；`save_password` 在导出时强制写 false，
/// 导入时也强制忽略，避免“配置说有密码、Vault 里其实没有”的假状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileBundle {
    pub format: String,
    pub version: u32,
    /// 导出程序标识（仅用于排障，不参与导入校验）。
    pub exported_by: String,
    pub profiles: Vec<Profile>,
    /// 被外置到 Vault 的凭据引用（单独标注，不含凭据）。
    pub vault_refs: Vec<VaultRef>,
}

impl Default for ProfileBundle {
    fn default() -> Self {
        Self {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            exported_by: format!("xtervo {}", env!("CARGO_PKG_VERSION")),
            profiles: Vec::new(),
            vault_refs: Vec::new(),
        }
    }
}

/// 自有格式导入结果：成功数、重命名数、跳过原因、Vault 引用数。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BundleImportReport {
    pub added: usize,
    /// 因为与已有 Profile 重名而被改名的数量（`name (copy N)`）。
    pub renamed: usize,
    /// 校验失败被跳过的 `(名字, 原因)`；不静默丢弃。
    pub skipped: Vec<(String, String)>,
    /// 导出文件中标注的 Vault 引用数（提示用户需要重新输入密码）。
    pub vault_refs: usize,
}

/// 导出自有格式（含版本号，绝不包含密码）。
///
/// - `format = "xtervo.profiles"`、`version = 1`；
/// - `save_password` 一律写成 false，避免导入方误以为凭据随文件迁移；
/// - 原本 `save_password = true` 的 Profile 在 `[[vault_refs]]` 单独标注
///   （profile id/name + vault 键），只说明“曾保存在本机 Vault”，不含密码。
pub fn export_bundle(store: &ProfileStore) -> Result<String, String> {
    let mut bundle = ProfileBundle::default();
    for source in &store.profiles {
        let mut p = source.clone();
        if p.save_password {
            bundle.vault_refs.push(VaultRef::new(source));
            p.save_password = false;
        }
        bundle.profiles.push(p);
    }
    toml::to_string_pretty(&bundle).map_err(|e| format!("序列化失败: {e}"))
}

/// 导入自有格式：校验 format/version，逐条 `ProfileStore::add`。
///
/// 语义：
/// - 未来版本（`version > BUNDLE_VERSION`）与错误 `format` 整体拒绝，不改 store；
/// - 单条 Profile 校验失败只跳过并记录原因，其余照常导入；
/// - 重名自动改成 `name (copy N)`，不覆盖已有 Profile；
/// - 导入的 ID 一律重新分配、`save_password` 强制 false（凭据不随文件走）。
pub fn import_bundle(text: &str, store: &mut ProfileStore) -> Result<BundleImportReport, String> {
    let mut bundle: ProfileBundle =
        toml::from_str(text).map_err(|e| format!("解析 xtervo Profile 导出文件失败: {e}"))?;
    if bundle.format != BUNDLE_FORMAT {
        return Err(format!(
            "不是 xtervo Profile 导出文件（format={:?}，期望 {BUNDLE_FORMAT:?}）",
            bundle.format
        ));
    }
    if bundle.version == 0 || bundle.version > BUNDLE_VERSION {
        return Err(format!(
            "不支持的导出格式版本 v{}（本程序支持 v{BUNDLE_VERSION}）",
            bundle.version
        ));
    }
    let mut report = BundleImportReport {
        vault_refs: bundle.vault_refs.len(),
        ..BundleImportReport::default()
    };
    for mut p in bundle.profiles.drain(..) {
        p.id = 0;
        // 凭据不随导出文件走：无论文件里写了什么，导入后都必须重新输入。
        p.save_password = false;
        p.normalize_group();
        let original = p.name.trim().to_string();
        let renamed = store.profiles.iter().any(|q| q.name == original);
        if renamed {
            p.name = duplicate_name(&original, &store.profiles);
        }
        let display_name = p.name.clone();
        match store.add(p) {
            Ok(_) => {
                report.added += 1;
                if renamed {
                    report.renamed += 1;
                }
            }
            Err(e) => report.skipped.push((display_name, e)),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_is_bounded_and_monotonic() {
        use std::time::Duration;
        assert_eq!(Profile::reconnect_delay(1), Some(Duration::from_secs(2)));
        assert_eq!(Profile::reconnect_delay(2), Some(Duration::from_secs(5)));
        assert_eq!(Profile::reconnect_delay(3), Some(Duration::from_secs(10)));
        assert_eq!(Profile::reconnect_delay(4), None, "第 4 次应停止重连");
        assert!(Profile::reconnect_delay(1) < Profile::reconnect_delay(2));
        assert!(Profile::reconnect_delay(2) < Profile::reconnect_delay(3));
        // 默认关，且磁盘往返保留
        let p = Profile::default();
        assert!(!p.auto_reconnect);
        let mut on = Profile::default();
        on.auto_reconnect = true;
        let dir = tmpdir("reconnect");
        let path = dir.join("profiles.toml");
        let mut store = ProfileStore::default();
        on.name = "prod".into();
        store.add(on).unwrap();
        store.save_to(&path);
        assert!(ProfileStore::load_from(&path).profiles[0].auto_reconnect);
    }

    #[test]
    fn add_rejects_hotkey_without_modifier_via_validate() {
        // 表单保存走 ProfileStore::add/update -> profile.validate()，这里锁住这条链路。
        let mut store = ProfileStore::default();
        let mut p = Profile::default();
        p.name = "risky".into();
        p.hotkey = "shift+x".into();
        let err = store.add(p).unwrap_err();
        assert!(err.contains("Ctrl 或 Alt"), "{err}");
        assert!(store.profiles.is_empty(), "校验失败不能写入 store");

        let mut ok = Profile::default();
        ok.name = "fine".into();
        ok.hotkey = "ctrl+alt+k".into();
        let id = store.add(ok).expect("合法热键应能保存");
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].hotkey, "ctrl+alt+k");
        assert!(id >= 1);
    }

    #[test]
    fn profile_hotkey_parses_roundtrips_and_rejects_risky_bindings() {
        let mut p = Profile::default();
        assert!(p.hotkey_chord().is_none(), "空绑定 = 无热键");

        p.hotkey = "ctrl+alt+1".into();
        let chord = p.hotkey_chord().expect("应能解析");
        assert!(chord.mods.ctrl && chord.mods.alt);
        assert_eq!(chord.key, "1");
        p.validate().expect("带 Ctrl+Alt 的绑定合法");

        // 非法组合键
        p.hotkey = "ctrl+nonsense".into();
        assert!(p.hotkey_chord().is_none());
        assert!(p.validate().unwrap_err().contains("非法快捷键"));

        // 没有 Ctrl/Alt 会吞普通输入
        p.hotkey = "shift+x".into();
        assert!(p.validate().unwrap_err().contains("Ctrl 或 Alt"));

        // 磁盘往返保留 hotkey
        p.hotkey = "ctrl+alt+p".into();
        let dir = tmpdir("hotkey");
        let path = dir.join("profiles.toml");
        let mut store = ProfileStore::default();
        store.profiles.push(p.clone());
        store.next_id = 2;
        store.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles.len(), 1);
        assert_eq!(back.profiles[0].hotkey, "ctrl+alt+p");
        assert_eq!(back.profiles[0].hotkey_chord(), p.hotkey_chord());
    }

    #[test]
    fn plugin_ssh_transport_flag_roundtrips_and_validates() {
        let dir = tmpdir("plugin-ssh");
        let path = dir.join("profiles.toml");
        let mut p = Profile {
            kind: "ssh".into(),
            host: "example.test".into(),
            user: "alice".into(),
            auth: "agent".into(),
            transport: PLUGIN_TRANSPORT.into(),
            ..Profile::default()
        };
        p.validate().expect("ssh + transport=plugin 合法");
        assert!(p.is_plugin_ssh());

        let mut store = ProfileStore::default();
        store.profiles.push(p);
        store.next_id = 2;
        store.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles[0].transport, PLUGIN_TRANSPORT);
        assert!(back.profiles[0].is_plugin_ssh());

        // 未知后端/非 ssh kind 必须被拒绝，不能悄悄退化成别的连接方式。
        let mut bad = back.profiles[0].clone();
        bad.transport = "wishful".into();
        assert!(bad.validate().unwrap_err().contains("未知 SSH 后端"));
        let mut wrong_kind = back.profiles[0].clone();
        wrong_kind.kind = "local".into();
        assert!(
            !wrong_kind.is_plugin_ssh(),
            "local Profile 不能走 SSH plugin"
        );
    }

    #[test]
    fn legacy_plugin_ssh_kind_is_normalized_on_load() {
        let dir = tmpdir("plugin-ssh-kind");
        let path = dir.join("profiles.toml");
        std::fs::write(
            &path,
            r#"version = 2
next_id = 2

[[profiles]]
id = 1
name = "poc"
kind = "plugin-ssh"
host = "example.test"
port = 22
user = "alice"
auth = "agent"
"#,
        )
        .unwrap();
        let store = ProfileStore::load_from(&path);
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].kind, "ssh");
        assert_eq!(store.profiles[0].transport, PLUGIN_TRANSPORT);
        assert!(store.profiles[0].is_plugin_ssh());
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rt-prof-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(name: &str) -> Profile {
        Profile {
            name: name.into(),
            shell: "/bin/bash".into(),
            ..Profile::default()
        }
    }

    #[test]
    fn add_enforces_unique_nonempty_names_and_ids() {
        let mut s = ProfileStore::default();
        let a = s.add(sample("work")).unwrap();
        let b = s.add(sample("home")).unwrap();
        assert_ne!(a, b);
        assert!(s.add(sample("work")).is_err(), "同名要拒绝");
        assert!(s.add(sample("   ")).is_err(), "空名要拒绝");
        assert_eq!(s.profiles.len(), 2);
    }

    #[test]
    fn corrupt_store_is_read_only_and_keeps_original_bytes() {
        let dir = tmpdir("profile-corrupt-readonly");
        let path = dir.join("profiles.toml");
        std::fs::write(&path, b"this is not toml \xff\n").unwrap();
        let before = std::fs::read(&path).unwrap();
        let store = ProfileStore::load_from(&path);
        assert!(store.load_error.is_some(), "损坏文件必须进入只读状态");
        let err = store.save_to_checked(&path).unwrap_err();
        assert!(err.contains("拒绝覆盖"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "原文件不能被覆盖");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_cannot_be_exported() {
        let dir = tmpdir("profile-corrupt-export");
        let path = dir.join("profiles.toml");
        std::fs::write(&path, b"not toml").unwrap();
        let store = ProfileStore::load_from(&path);
        let err = store.export_bundle_checked().unwrap_err();
        assert!(err.contains("拒绝导出"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn future_store_is_read_only() {
        let dir = tmpdir("profile-future-readonly");
        let path = dir.join("profiles.toml");
        std::fs::write(
            &path,
            format!("version = {}\nprofiles = []\nnext_id = 1\n", VERSION + 1),
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let store = ProfileStore::load_from(&path);
        assert!(store.load_error.is_some());
        assert!(store.save_to_checked(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_checked_reports_failure() {
        let dir = tmpdir("savefail");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("profiles.toml");
        let store = ProfileStore::default();
        let err = store.save_to_checked(&path).unwrap_err();
        assert!(!err.is_empty(), "错误信息不能为空");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_and_atomic_save() {
        let dir = tmpdir("roundtrip");
        let path = dir.join("profiles.toml");
        let mut s = ProfileStore::default();
        s.add(Profile {
            name: "dev".into(),
            shell: "/bin/zsh".into(),
            args: vec!["-l".into()],
            cwd: Some("/home/user/work".into()),
            env: vec![("FOO".into(), "1".into())],
            ..Profile::default()
        })
        .unwrap();
        s.save_to(&path);
        assert!(!dir.join("profiles.toml.tmp").exists());

        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles.len(), 1);
        assert_eq!(back.profiles[0].shell, "/bin/zsh");
        assert_eq!(back.profiles[0].args, vec!["-l"]);
        assert_eq!(back.profiles[0].cwd.as_deref(), Some("/home/user/work"));
        assert_eq!(
            back.profiles[0].env,
            vec![("FOO".to_string(), "1".to_string())]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn appearance_fields_roundtrip_and_missing_inherits() {
        let dir = tmpdir("appearance");
        let path = dir.join("profiles.toml");
        let mut s = ProfileStore::default();
        s.add(Profile {
            name: "pretty".into(),
            font_size: Some(18.0),
            theme: Some("catppuccin-mocha".into()),
            cursor_shape: Some("underline".into()),
            cursor_blink: Some("off".into()),
            scrollback: Some(12_000),
            ..Profile::default()
        })
        .unwrap();
        s.add(Profile {
            name: "inherit".into(),
            ..Profile::default()
        })
        .unwrap();
        s.save_to(&path);

        let back = ProfileStore::load_from(&path);
        let pretty = back.profiles.iter().find(|p| p.name == "pretty").unwrap();
        assert_eq!(pretty.effective_font_size(), Some(18.0));
        assert_eq!(pretty.effective_theme(), Some("catppuccin-mocha"));
        assert_eq!(pretty.effective_cursor_shape_name(), Some("underline"));
        assert_eq!(pretty.effective_cursor_blink(), Some(false));
        assert_eq!(pretty.effective_scrollback(), Some(12_000));

        let inherit = back.profiles.iter().find(|p| p.name == "inherit").unwrap();
        assert_eq!(inherit.effective_font_size(), None);
        assert_eq!(inherit.effective_theme(), None);
        assert_eq!(inherit.effective_cursor_shape(), None);
        assert_eq!(inherit.effective_cursor_blink(), None);
        assert_eq!(inherit.effective_scrollback(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_without_appearance_fields_loads_as_inherit_without_rewrite() {
        let dir = tmpdir("v2-additive");
        let path = dir.join("profiles.toml");
        let original = r#"
version = 2
next_id = 2

[[profiles]]
id = 1
name = "old"
kind = "local"
shell = "/bin/sh"
"#;
        std::fs::write(&path, original).unwrap();
        let store = ProfileStore::load_from(&path);
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].font_size, None);
        assert_eq!(store.profiles[0].theme, None);
        assert_eq!(store.profiles[0].cursor_shape, None);
        assert_eq!(store.profiles[0].cursor_blink, None);
        assert_eq!(store.profiles[0].scrollback, None);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "v2 additive 字段缺失时不应因读盘而改写用户文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hand_written_appearance_is_normalized_on_load() {
        let dir = tmpdir("appearance-normalize");
        let path = dir.join("profiles.toml");
        std::fs::write(
            &path,
            r#"
version = 2
next_id = 2

[[profiles]]
id = 1
name = "odd"
kind = "local"
font_size = 99.0
theme = "  "
cursor_shape = "  UNDERLINE "
cursor_blink = " OFF "
scrollback = 0
"#,
        )
        .unwrap();
        let store = ProfileStore::load_from(&path);
        let p = &store.profiles[0];
        assert_eq!(p.font_size, Some(40.0), "读盘时夹取到安全上限");
        assert_eq!(p.theme, None, "空白主题 = 继承全局");
        assert_eq!(
            p.cursor_shape.as_deref(),
            Some("UNDERLINE"),
            "trim 保留原始大小写"
        );
        assert_eq!(p.cursor_blink.as_deref(), Some("off"));
        assert_eq!(p.scrollback, None, "0 行视为继承全局");
        assert_eq!(p.effective_cursor_shape_name(), Some("UNDERLINE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn appearance_validation_rejects_uninterpretable_values() {
        let base = sample("a");
        for bad in [4.0, 100.0, f32::NAN, 0.0] {
            let p = Profile {
                font_size: Some(bad),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "font_size={bad} 必须拒绝");
        }
        let p = Profile {
            cursor_shape: Some("diamond".into()),
            ..base.clone()
        };
        assert!(p.validate().unwrap_err().contains("光标形状"));
        let p = Profile {
            cursor_blink: Some("sometimes".into()),
            ..base.clone()
        };
        assert!(p.validate().unwrap_err().contains("闪烁"));
        let p = Profile {
            scrollback: Some(0),
            ..base.clone()
        };
        assert!(p.validate().unwrap_err().contains("scrollback"));
        // 合法边界/别名可通过
        for (size, shape, blink) in [
            (MIN_FONT_SIZE, "block", "on"),
            (MAX_FONT_SIZE, "ibeam", "off"),
            (15.0, "bar", "system"),
            (15.0, "hollow-block", "ON"),
        ] {
            let p = Profile {
                font_size: Some(size),
                cursor_shape: Some(shape.into()),
                cursor_blink: Some(blink.into()),
                ..base.clone()
            };
            assert!(p.validate().is_ok(), "{size} {shape} {blink} 应通过");
        }
        // 空白 = 继承，不算非法值
        let p = Profile {
            cursor_shape: Some("  ".into()),
            cursor_blink: Some("".into()),
            ..base
        };
        assert!(p.validate().is_ok());
    }

    #[test]
    fn appearance_helpers_cover_aliases_and_inherit_semantics() {
        let p = Profile {
            cursor_blink: Some("system".into()),
            cursor_shape: Some("a custom shape".into()),
            theme: Some(" auto ".into()),
            ..Profile::default()
        };
        assert_eq!(p.effective_cursor_blink(), None, "system 表示交给全局");
        assert_eq!(p.effective_cursor_shape(), Some(CursorShape::Block));
        assert_eq!(p.effective_theme(), Some("auto"));
        let p = Profile {
            cursor_shape: Some("beam".into()),
            ..Profile::default()
        };
        assert_eq!(p.effective_cursor_shape(), Some(CursorShape::Beam));
        let p = Profile {
            cursor_blink: Some(" true ".into()),
            ..Profile::default()
        };
        assert_eq!(p.effective_cursor_blink(), Some(true));
    }

    #[test]
    fn add_and_update_normalize_optional_appearance() {
        let mut s = ProfileStore::default();
        let id = s
            .add(Profile {
                name: "n".into(),
                theme: Some("  yaru-dark  ".into()),
                cursor_blink: Some(" OFF ".into()),
                ..Profile::default()
            })
            .unwrap();
        let p = s.get(id).unwrap();
        assert_eq!(p.theme.as_deref(), Some("yaru-dark"));
        assert_eq!(p.cursor_blink.as_deref(), Some("off"));
        let mut edited = p.clone();
        edited.theme = Some("   ".into());
        edited.font_size = Some(20.04);
        s.update(id, edited).unwrap();
        let p = s.get(id).unwrap();
        assert_eq!(p.theme, None);
        assert_eq!(p.font_size, Some(20.0), "字号保留一位小数");
    }

    #[test]
    fn broken_file_keeps_original() {
        let dir = tmpdir("broken");
        let path = dir.join("profiles.toml");
        let broken = "profiles = [oops\n";
        std::fs::write(&path, broken).unwrap();
        let s = ProfileStore::load_from(&path);
        assert!(s.profiles.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_ids_are_repaired_on_load() {
        let dir = tmpdir("ids");
        let path = dir.join("profiles.toml");
        std::fs::write(
            &path,
            r#"
version = 1
next_id = 1

[[profiles]]
id = 7
name = "a"
shell = "/bin/sh"

[[profiles]]
id = 7
name = "b"
shell = "/bin/sh"
"#,
        )
        .unwrap();
        let s = ProfileStore::load_from(&path);
        assert_eq!(s.profiles.len(), 2);
        let ids: std::collections::HashSet<u64> = s.profiles.iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), 2, "重复 ID 应被修正");
        assert!(s.next_id > *ids.iter().max().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_command_builds_openssh_args() {
        let p = Profile {
            kind: "ssh".into(),
            host: "example.com".into(),
            port: 2222,
            user: "yt".into(),
            auth: "key".into(),
            key_path: "/home/user/.ssh/id_ed25519".into(),
            ..Profile::default()
        };
        let (prog, args) = p.ssh_command();
        assert_eq!(prog, "ssh");
        assert_eq!(
            args,
            vec![
                "-i",
                "/home/user/.ssh/id_ed25519",
                "-p",
                "2222",
                "-l",
                "yt",
                "example.com"
            ]
        );

        let agent = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: "agent".into(),
            ..Profile::default()
        };
        assert_eq!(agent.ssh_command().1, vec!["-p", "22", "-l", "u", "h"]);
        let mut x11 = agent.clone();
        x11.x11_forward = true;
        assert!(x11.ssh_command().1.contains(&"-X".to_string()));
        let mut alg = agent.clone();
        alg.ciphers = "aes256-gcm@openssh.com".into();
        alg.macs = "hmac-sha2-256".into();
        alg.kex_algorithms = "curve25519-sha256".into();
        alg.proxy_command = "nc %h %p".into();
        let args = alg.ssh_command().1;
        for item in [
            "Ciphers=aes256-gcm@openssh.com",
            "MACs=hmac-sha2-256",
            "KexAlgorithms=curve25519-sha256",
            "ProxyCommand=nc %h %p",
        ] {
            assert!(args.contains(&item.to_string()), "{args:?}");
        }

        let with_extra = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: "agent".into(),
            extra_args: vec!["-o".into(), "UserKnownHostsFile=/tmp/kh".into()],
            ..Profile::default()
        };
        assert_eq!(
            with_extra.ssh_command().1,
            vec![
                "-p",
                "22",
                "-l",
                "u",
                "-o",
                "UserKnownHostsFile=/tmp/kh",
                "h"
            ]
        );
    }

    #[test]
    fn ssh_key_path_expands_tilde() {
        let p = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: "key".into(),
            key_path: "~/.ssh/id_ed25519".into(),
            ..Profile::default()
        };
        let (_, args) = p.ssh_command();
        let expected = crate::config::expand_tilde("~/.ssh/id_ed25519")
            .display()
            .to_string();
        assert_eq!(args[1], expected);
    }

    #[test]
    fn password_auth_ssh_command_is_password_only() {
        let p = Profile {
            kind: "ssh".into(),
            host: "127.0.0.1".into(),
            port: 2222,
            user: "test".into(),
            auth: "password".into(),
            save_password: true,
            extra_args: vec!["-o".into(), "UserKnownHostsFile=/tmp/kh".into()],
            ..Profile::default()
        };
        let (prog, args) = p.ssh_command();
        assert_eq!(prog, "ssh");
        assert_eq!(
            args,
            vec![
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "PreferredAuthentications=password,keyboard-interactive",
                "-o",
                "KbdInteractiveAuthentication=yes",
                "-p",
                "2222",
                "-l",
                "test",
                "-o",
                "UserKnownHostsFile=/tmp/kh",
                "127.0.0.1",
            ],
            "auth=password 必须禁用公钥、只走密码（kbd-int 兜底）"
        );
        // 其它认证方式不应被注入。
        for auth in ["agent", "key"] {
            let other = Profile {
                auth: auth.into(),
                ..p.clone()
            };
            let args = other.ssh_command().1;
            assert!(
                !args.iter().any(|a| a == "PubkeyAuthentication=no"),
                "auth={auth}"
            );
            assert!(
                !args
                    .iter()
                    .any(|a| a.starts_with("PreferredAuthentications=")),
                "auth={auth}"
            );
        }
    }

    #[test]
    fn update_keeps_id_and_rejects_duplicate_names() {
        let mut s = ProfileStore::default();
        let a = s.add(sample("a")).unwrap();
        let b = s.add(sample("b")).unwrap();
        let mut edited = sample("a2");
        edited.shell = "/bin/zsh".into();
        s.update(a, edited).unwrap();
        assert_eq!(s.get(a).unwrap().name, "a2");
        assert_eq!(s.get(a).unwrap().shell, "/bin/zsh");
        // 改成别人的名字要拒绝
        assert!(s.update(a, sample("b")).is_err());
        // 空名拒绝
        assert!(s.update(a, sample("  ")).is_err());
        assert_eq!(s.profiles.len(), 2);
        assert_eq!(s.get(b).unwrap().name, "b");
    }

    #[test]
    fn forward_validation_helper() {
        assert!(validate_forward("8080:localhost:80").is_ok());
        assert!(validate_forward("8080:127.0.0.1:80").is_ok());
        assert!(validate_forward("8080").is_err());
        assert!(validate_forward("0:h:80").is_err());
        assert!(validate_forward("8080:h:0").is_err());
        assert!(validate_forward("8080::80").is_err());
    }

    #[test]
    fn ssh_forwards_become_dash_l_args() {
        let p = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            local_forwards: vec!["8080:localhost:80".into(), "5432:db.internal:5432".into()],
            ..Profile::default()
        };
        assert_eq!(
            p.ssh_command().1,
            vec![
                "-p",
                "22",
                "-l",
                "u",
                "-L",
                "8080:localhost:80",
                "-L",
                "5432:db.internal:5432",
                "h"
            ]
        );
        let bad = Profile {
            local_forwards: vec!["8080".into()],
            ..p.clone()
        };
        assert!(bad.validate().unwrap_err().contains("端口转发"));
        let bad_port = Profile {
            local_forwards: vec!["0:h:80".into()],
            ..p
        };
        assert!(bad_port.validate().is_err());
    }

    #[test]
    fn ssh_remote_dynamic_forwards_and_proxy_jump_become_args() {
        let p = Profile {
            kind: "ssh".into(),
            host: "target".into(),
            port: 22,
            user: "u".into(),
            remote_forwards: vec!["8080:localhost:80".into()],
            dynamic_forwards: vec!["1080".into(), "127.0.0.1:1081".into()],
            proxy_jump: " jump@bastion:2222 ".into(),
            agent_forward: true,
            ..Profile::default()
        };
        assert_eq!(
            p.ssh_command().1,
            vec![
                "-A",
                "-J",
                "jump@bastion:2222",
                "-p",
                "22",
                "-l",
                "u",
                "-R",
                "8080:localhost:80",
                "-D",
                "1080",
                "-D",
                "127.0.0.1:1081",
                "target",
            ]
        );
        assert!(p.validate().is_ok(), "合法的新转发/跳板字段应通过校验");

        // 空字段保持旧命令完全不变（additive）。
        let old = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            ..Profile::default()
        };
        assert_eq!(old.ssh_command().1, vec!["-p", "22", "-l", "u", "h"]);
    }

    #[test]
    fn new_ssh_field_validation_rejects_bad_specs() {
        let base = Profile {
            kind: "ssh".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            ..Profile::default()
        };
        for spec in ["8080:localhost:80", "127.0.0.1:8080:localhost:80"] {
            let p = Profile {
                remote_forwards: vec![spec.into()],
                ..base.clone()
            };
            assert!(p.validate().is_ok(), "remote {spec}");
        }
        for spec in ["", "8080", "0:localhost:80", "8080:localhost:0", "a:b"] {
            let p = Profile {
                remote_forwards: vec![spec.into()],
                ..base.clone()
            };
            assert!(p.validate().is_err(), "remote 应拒绝 {spec:?}");
        }
        for spec in ["1080", "127.0.0.1:1080"] {
            let p = Profile {
                dynamic_forwards: vec![spec.into()],
                ..base.clone()
            };
            assert!(p.validate().is_ok(), "dynamic {spec}");
        }
        for spec in ["", "0", "127.0.0.1", "a:b:c"] {
            let p = Profile {
                dynamic_forwards: vec![spec.into()],
                ..base.clone()
            };
            assert!(p.validate().is_err(), "dynamic 应拒绝 {spec:?}");
        }
        for spec in ["", "user@jump:2222", "jump,jump2", "::1"] {
            let p = Profile {
                proxy_jump: spec.into(),
                ..base.clone()
            };
            assert!(p.validate().is_ok(), "jump {spec:?}");
        }
        for spec in ["-oProxyCommand=evil", "jump host"] {
            let p = Profile {
                proxy_jump: spec.into(),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "jump 应拒绝 {spec:?}");
        }
    }

    #[test]
    fn old_profiles_toml_without_new_ssh_fields_still_loads() {
        let dir = tmpdir("additive-ssh");
        let path = dir.join("profiles.toml");
        // 模拟 v2 旧文件：没有 remote_forwards/dynamic_forwards/proxy_jump/agent_forward。
        std::fs::write(
            &path,
            r#"
version = 2
next_id = 2

[[profiles]]
id = 1
name = "old-ssh"
kind = "ssh"
host = "example.com"
port = 2222
user = "yt"
auth = "key"
key_path = "/home/user/.ssh/id_ed25519"
local_forwards = ["8080:localhost:80"]
"#,
        )
        .unwrap();
        let store = ProfileStore::load_from(&path);
        let p = &store.profiles[0];
        assert_eq!(p.name, "old-ssh");
        assert!(p.remote_forwards.is_empty());
        assert!(p.dynamic_forwards.is_empty());
        assert!(p.proxy_jump.is_empty());
        assert!(!p.agent_forward);
        assert_eq!(
            p.ssh_command().1,
            vec![
                "-i",
                "/home/user/.ssh/id_ed25519",
                "-p",
                "2222",
                "-l",
                "yt",
                "-L",
                "8080:localhost:80",
                "example.com",
            ],
            "旧 profiles.toml 读入后命令保持不变"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn telnet_and_serial_commands() {
        let t = Profile {
            kind: "telnet".into(),
            host: "10.0.0.1".into(),
            port: 23,
            ..Profile::default()
        };
        assert_eq!(
            t.telnet_command(),
            (
                "telnet".to_string(),
                vec!["10.0.0.1".to_string(), "23".to_string()]
            )
        );

        let s = Profile {
            kind: "serial".into(),
            serial_port: "/dev/ttyUSB0".into(),
            baud: 115200,
            ..Profile::default()
        };
        assert_eq!(
            s.serial_command(),
            (
                "socat".to_string(),
                vec![
                    "-,raw,echo=0".to_string(),
                    "/dev/ttyUSB0,raw,echo=0,b115200".to_string()
                ]
            )
        );
    }

    #[test]
    fn serial_input_and_timestamp_defaults_roundtrip_and_validate() {
        // 旧 profiles.toml 缺字段：additive 默认 text / 关。
        let old: Profile = toml::from_str(
            r#"
name = "serial-old"
kind = "serial"
serial_port = "/dev/ttyUSB0"
baud = 115200
"#,
        )
        .expect("old serial profile parses");
        assert_eq!(old.serial_input, "text");
        assert!(!old.serial_timestamp);
        old.validate().expect("defaults must validate");

        // 新值能落盘并读回。
        let mut p = old.clone();
        p.serial_input = "hex".into();
        p.serial_timestamp = true;
        p.validate().expect("hex + timestamp validates");
        let dir = tmpdir("serial-input");
        let path = dir.join("profiles.toml");
        let mut store = ProfileStore::default();
        store.profiles.push(p);
        store.next_id = 2;
        store.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles[0].serial_input, "hex");
        assert!(back.profiles[0].serial_timestamp);

        // 未知输入模式必须拒绝，不能静默退回 text。
        for bad in ["", "line", "HEX "] {
            let mut invalid = back.profiles[0].clone();
            invalid.serial_input = bad.into();
            let err = invalid.validate().unwrap_err();
            assert!(err.contains("串口输入模式"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn validate_by_kind() {
        let mut ssh = Profile {
            name: "s".into(),
            kind: "ssh".into(),
            host: String::new(),
            user: String::new(),
            ..Profile::default()
        };
        assert!(ssh.validate().unwrap_err().contains("主机"));
        ssh.host = "example.com".into();
        ssh.user = "yt".into();
        ssh.port = 22;
        assert!(ssh.validate().is_ok());
        ssh.port = 0;
        assert!(ssh.validate().is_err());
        ssh.port = 2222;
        ssh.auth = "key".into();
        assert!(ssh.validate().unwrap_err().contains("私钥"));
        ssh.key_path = "/home/user/.ssh/id_ed25519".into();
        assert!(ssh.validate().is_ok());

        let mut serial = Profile {
            name: "c".into(),
            kind: "serial".into(),
            ..Profile::default()
        };
        assert!(serial.validate().is_err());
        serial.serial_port = "/dev/ttyUSB0".into();
        assert!(serial.validate().is_ok());

        let mut telnet = Profile {
            name: "t".into(),
            kind: "telnet".into(),
            ..Profile::default()
        };
        assert!(telnet.validate().is_err());
        telnet.host = "10.0.0.1".into();
        assert!(telnet.validate().is_ok());

        let mut bogus = Profile {
            name: "x".into(),
            ..Profile::default()
        };
        bogus.kind = "carrier-pigeon".into();
        assert!(bogus.validate().unwrap_err().contains("未知"));
    }

    #[test]
    fn v1_file_is_migrated_and_written_back() {
        let dir = tmpdir("v1");
        let path = dir.join("profiles.toml");
        // v1：没有 kind 字段
        std::fs::write(
            &path,
            r#"
version = 1
next_id = 2

[[profiles]]
id = 1
name = "old"
shell = "/bin/sh"
args = []
cwd = "/tmp"
env = []
"#,
        )
        .unwrap();
        let store = ProfileStore::load_from(&path);
        assert_eq!(store.version, VERSION);
        assert_eq!(store.profiles[0].kind, "local");
        // 新增外观字段对 v1 文件是 additive：迁移后为 None（继承全局）。
        assert_eq!(store.profiles[0].font_size, None);
        assert_eq!(store.profiles[0].theme, None);
        // 迁移已写回文件
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("version = 2"), "{text}");
        assert!(text.contains("kind = \"local\""), "{text}");
        assert!(!text.contains("font_size"), "None 不应写出外观键: {text}");
        // 迁移前备份保留原始 v1 内容（回滚/排障用）
        let backup = dir.join("profiles.toml.v1.bak");
        let original = std::fs::read_to_string(&backup).expect("应生成迁移前备份");
        assert!(original.contains("version = 1"), "{original}");
        assert!(!original.contains("version = 2"), "{original}");
        // 迁移后的文件还能再次正常读取，且不会重复备份
        let again = ProfileStore::load_from(&path);
        assert_eq!(again.profiles.len(), 1);
        assert_eq!(again.profiles[0].kind, "local");
        assert!(!dir.join("profiles.toml.v2.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_serialization_has_no_plaintext_password() {
        // Profile 根本没有 password 字段；password 认证只持久化 save_password 标志。
        let p = Profile {
            kind: "ssh".into(),
            host: "example.com".into(),
            port: 22,
            user: "yt".into(),
            auth: "password".into(),
            save_password: true,
            ..Profile::default()
        };
        let text = toml::to_string_pretty(&p).unwrap();
        assert!(
            !text.contains("hunter2"),
            "序列化结果不能含明文密码: {text}"
        );
        assert!(text.contains("save_password = true"), "{text}");
        for line in text.lines() {
            if let Some((key, _)) = line.split_once('=') {
                assert_ne!(key.trim(), "password", "不允许出现 password 字段: {line}");
            }
        }
        let back: Profile = toml::from_str(&text).unwrap();
        assert_eq!(back.auth, "password");
        assert!(back.save_password);
        assert!(!Profile::default().save_password, "默认不保存密码");
    }

    #[test]
    fn remove_works_and_new_ids_not_reused() {
        let mut s = ProfileStore::default();
        let a = s.add(sample("a")).unwrap();
        assert!(s.remove(a));
        assert!(!s.remove(a));
        let b = s.add(sample("b")).unwrap();
        assert_ne!(a, b, "删除后 ID 不该复用");
    }

    #[test]
    fn filter_matches_name_host_kind_case_insensitively() {
        let profiles = vec![
            Profile {
                name: "Work".into(),
                ..Profile::default()
            },
            Profile {
                name: "Prod".into(),
                kind: "ssh".into(),
                host: "Example.COM".into(),
                user: "yt".into(),
                ..Profile::default()
            },
            Profile {
                name: "串口".into(),
                kind: "serial".into(),
                ..Profile::default()
            },
        ];
        // 名字大小写不敏感
        assert_eq!(filter_indices(&profiles, "WORK"), vec![0]);
        assert_eq!(filter_indices(&profiles, "work"), vec![0]);
        // host 也参与匹配
        assert_eq!(filter_indices(&profiles, "example"), vec![1]);
        // kind 也参与匹配
        assert_eq!(filter_indices(&profiles, "SSH"), vec![1]);
        assert_eq!(filter_indices(&profiles, "串"), vec![2]);
        // 空查询 / 全空白 = 恢复全部
        assert_eq!(filter_indices(&profiles, ""), vec![0, 1, 2]);
        assert_eq!(filter_indices(&profiles, "   "), vec![0, 1, 2]);
        // 无命中
        assert!(filter_indices(&profiles, "zzz").is_empty());
    }

    #[test]
    fn default_index_resolves_and_falls_back() {
        let mut s = ProfileStore::default();
        let a = s.add(sample("a")).unwrap();
        let b = s.add(sample("b")).unwrap();
        assert_eq!(s.default_index(a), Some(0));
        assert_eq!(s.default_index(b), Some(1));
        // 0 = 未设置；失效 ID = 回退默认 shell，不 panic
        assert_eq!(s.default_index(0), None);
        assert_eq!(s.default_index(b + 99), None);
        s.remove(a);
        assert_eq!(s.default_index(a), None, "删除默认 Profile 后解析不到");
        assert_eq!(s.default_index(b), Some(0));
    }

    #[test]
    fn duplicate_assigns_new_id_and_dedupes_copy_names() {
        let dir = tmpdir("duplicate");
        let path = dir.join("profiles.toml");
        let mut s = ProfileStore::default();
        let a = s
            .add(Profile {
                name: "work".into(),
                shell: "/bin/zsh".into(),
                ..Profile::default()
            })
            .unwrap();
        let d1 = s.duplicate(a).unwrap();
        let d2 = s.duplicate(a).unwrap();
        assert_ne!(a, d1);
        assert_ne!(d1, d2);
        assert_eq!(s.get(d1).unwrap().name, "work (copy 1)");
        assert_eq!(s.get(d2).unwrap().name, "work (copy 2)");
        // 字段全量复制，ID/名字除外
        assert_eq!(s.get(d1).unwrap().shell, "/bin/zsh");
        assert_eq!(s.get(d1).unwrap().kind, "local");
        // 落盘后仍可读回
        s.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles.len(), 3);
        assert_eq!(back.get(d2).unwrap().name, "work (copy 2)");
        assert!(back.next_id > d2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_name_helper_handles_existing_copies() {
        let existing = vec![
            Profile {
                name: "work (copy 1)".into(),
                ..Profile::default()
            },
            Profile {
                name: "work (copy 2)".into(),
                ..Profile::default()
            },
        ];
        assert_eq!(duplicate_name("work", &existing), "work (copy 3)");
        assert_eq!(duplicate_name("  work  ", &[]), "work (copy 1)");
    }

    #[test]
    fn duplicate_missing_profile_is_rejected() {
        let mut s = ProfileStore::default();
        assert!(s.duplicate(42).is_err());
        assert!(s.profiles.is_empty());
    }

    #[test]
    fn custom_title_overrides_tab_title_and_roundtrips() {
        // 空/空白 = 用 Profile 名（不写出一条空标题）。
        let mut p = sample("work");
        assert_eq!(p.effective_title(), "work");
        p.title = Some("  ".into());
        p.normalize_appearance();
        assert_eq!(p.title, None);
        assert_eq!(p.effective_title(), "work");

        // 自定义标题进 Tab、进磁盘、原样读回。
        let dir = tmpdir("title");
        let path = dir.join("profiles.toml");
        let mut s = ProfileStore::default();
        s.add(Profile {
            name: "work".into(),
            title: Some("  prod deploy  ".into()),
            shell: "/bin/zsh".into(),
            ..Profile::default()
        })
        .unwrap();
        assert_eq!(s.profiles[0].effective_title(), "prod deploy");
        s.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles[0].title.as_deref(), Some("prod deploy"));
        assert_eq!(back.profiles[0].effective_title(), "prod deploy");

        // 没有 title 的旧文件保持继承 name，且读盘不改写原文件。
        let old = r#"
version = 2
next_id = 2

[[profiles]]
id = 1
name = "legacy"
kind = "local"
"#;
        std::fs::write(&path, old).unwrap();
        let store = ProfileStore::load_from(&path);
        assert_eq!(store.profiles[0].title, None);
        assert_eq!(store.profiles[0].effective_title(), "legacy");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_start_dir_reports_dir_file_and_missing() {
        let dir = tmpdir("cwd-test");
        assert!(test_start_dir("").unwrap_err().contains("为空"));
        assert!(test_start_dir("   ").is_err());
        let ok = test_start_dir(dir.to_str().unwrap()).unwrap();
        assert_eq!(ok, dir);

        let file = dir.join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        assert!(test_start_dir(file.to_str().unwrap())
            .unwrap_err()
            .contains("不是目录"));

        let missing = dir.join("nope");
        assert!(test_start_dir(missing.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn group_is_additive_normalized_and_legacy_file_untouched() {
        // 旧 v2 profiles.toml 没有 group：读入 = 未分组，且不改写原文件。
        let dir = tmpdir("group-legacy");
        let path = dir.join("profiles.toml");
        let old = r#"
version = 2
next_id = 2

[[profiles]]
id = 1
name = "legacy"
kind = "local"
"#;
        std::fs::write(&path, old).unwrap();
        let store = ProfileStore::load_from(&path);
        assert_eq!(store.profiles[0].group, "");
        assert_eq!(store.profiles[0].effective_group(), None);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            old,
            "旧文件不该被改写"
        );

        // 新字段：add/update 去空白，落盘后原样读回。
        let mut s = ProfileStore::default();
        let id = s
            .add(Profile {
                name: "work".into(),
                group: "  Team A  ".into(),
                ..Profile::default()
            })
            .unwrap();
        assert_eq!(s.get(id).unwrap().group, "Team A");
        assert_eq!(s.get(id).unwrap().effective_group(), Some("Team A"));
        s.save_to(&path);
        let back = ProfileStore::load_from(&path);
        assert_eq!(back.profiles[0].group, "Team A");

        let mut edited = s.get(id).unwrap().clone();
        edited.group = "   ".into();
        s.update(id, edited).unwrap();
        assert_eq!(s.get(id).unwrap().group, "", "空白分组 = 未分组");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grouped_indices_orders_named_groups_then_ungrouped_and_filters() {
        let profiles = vec![
            Profile {
                name: "alpha".into(),
                group: "Work".into(),
                ..Profile::default()
            },
            Profile {
                name: "beta".into(),
                ..Profile::default()
            },
            Profile {
                name: "gamma".into(),
                group: "work".into(),
                ..Profile::default()
            },
            Profile {
                name: "delta".into(),
                group: "Lab".into(),
                ..Profile::default()
            },
            Profile {
                name: "epsilon".into(),
                group: "Work".into(),
                ..Profile::default()
            },
            Profile {
                name: "prod".into(),
                group: "Lab".into(),
                kind: "ssh".into(),
                host: "example".into(),
                user: "u".into(),
                ..Profile::default()
            },
        ];
        let buckets = grouped_indices(&profiles, "");
        let names: Vec<Option<&str>> = buckets.iter().map(|b| b.name.as_deref()).collect();
        assert_eq!(
            names,
            vec![Some("Lab"), Some("Work"), Some("work"), None],
            "命名分组按大小写不敏感排序，未分组最后"
        );
        assert_eq!(buckets[0].indices, vec![3, 5]);
        assert_eq!(buckets[1].indices, vec![0, 4]);
        assert_eq!(buckets[2].indices, vec![2]);
        assert_eq!(buckets[3].indices, vec![1]);

        // 搜索：分组名参与匹配；空过滤组不产生标题。
        let by_group = grouped_indices(&profiles, "WORK");
        let names: Vec<Option<&str>> = by_group.iter().map(|b| b.name.as_deref()).collect();
        assert_eq!(names, vec![Some("Work"), Some("work")]);
        assert_eq!(by_group[0].indices, vec![0, 4]);
        assert_eq!(by_group[1].indices, vec![2]);

        // 原 name/host/kind 搜索语义不变。
        assert_eq!(filter_indices(&profiles, "delta"), vec![3]);
        assert_eq!(filter_indices(&profiles, "EXAMPLE"), vec![5]);
        assert_eq!(filter_indices(&profiles, "ssh"), vec![5]);
        assert!(grouped_indices(&profiles, "no-such-thing").is_empty());
    }

    #[test]
    fn grouped_indices_large_inventory_is_stable_sorted_and_lossless() {
        // Tabby 的 profiles.util 回归覆盖：10k Profile / 1k 分组时顺序稳定、
        // 无重复桶、无索引丢失，且未分组固定最后。
        let mut profiles = Vec::with_capacity(10_000);
        for i in 0..10_000usize {
            let group = match i % 5 {
                0 => String::new(),
                1 => format!("Team-{:03}", (i / 5) % 1_000),
                2 => format!("team-{:03}", (i / 5) % 1_000),
                3 => "Ops".to_string(),
                _ => format!("lab-{:03}", (i / 5) % 1_000),
            };
            profiles.push(Profile {
                name: format!("profile-{i:05}"),
                group,
                ..Profile::default()
            });
        }

        let buckets = grouped_indices(&profiles, "");
        assert_eq!(buckets.last().and_then(|b| b.name.as_ref()), None);
        assert_eq!(buckets.last().unwrap().indices.len(), 2_000);

        // 命名分组按大小写不敏感排序，大小写不同仍保留为两个桶。
        let mut prev: Option<String> = None;
        let mut all: Vec<usize> = Vec::with_capacity(10_000);
        for bucket in &buckets {
            if let Some(name) = &bucket.name {
                let key = name.to_lowercase();
                if let Some(p) = &prev {
                    assert!(p <= &key, "分组排序错误: {p} > {key}");
                }
                prev = Some(key);
            }
            for &idx in &bucket.indices {
                assert_eq!(
                    profiles[idx].effective_group().is_some(),
                    bucket.name.is_some()
                );
                // 组内保持 store 顺序
                if let Some(&last) = all.last() {
                    if profiles[last].effective_group() == profiles[idx].effective_group() {
                        assert!(last < idx, "组内顺序被打乱: {last} >= {idx}");
                    }
                }
                all.push(idx);
            }
        }
        all.sort_unstable();
        assert_eq!(all, (0..10_000).collect::<Vec<_>>(), "索引必须恰好覆盖一次");
        assert_eq!(buckets, grouped_indices(&profiles, ""), "重复调用必须稳定");

        // 分组名搜索只保留命中的桶。
        let filtered = grouped_indices(&profiles, "ops");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name.as_deref(), Some("Ops"));
        assert_eq!(filtered[0].indices.len(), 2_000);
    }

    #[test]
    fn bundle_export_marks_vault_refs_and_never_carries_secrets() {
        let mut store = ProfileStore::default();
        store
            .add(Profile {
                name: "prod".into(),
                group: "Ops".into(),
                kind: "ssh".into(),
                host: "prod.example".into(),
                user: "yt".into(),
                auth: "password".into(),
                save_password: true,
                ..Profile::default()
            })
            .unwrap();
        store
            .add(Profile {
                name: "dev".into(),
                ..Profile::default()
            })
            .unwrap();

        let text = export_bundle(&store).expect("导出应成功");
        let bundle: ProfileBundle = toml::from_str(&text).expect("导出文件必须可解析");
        assert_eq!(bundle.format, BUNDLE_FORMAT);
        assert_eq!(bundle.version, BUNDLE_VERSION);
        assert_eq!(bundle.profiles.len(), 2);
        assert_eq!(bundle.vault_refs.len(), 1);
        let vault = &bundle.vault_refs[0];
        assert_eq!(
            (vault.profile.as_str(), vault.field.as_str()),
            ("prod", "password")
        );
        assert_eq!(vault.vault_key, "profile:1");
        assert!(!vault.exported, "导出文件不含凭据");
        assert!(
            bundle.profiles.iter().all(|p| !p.save_password),
            "save_password 必须写 false"
        );
        assert!(bundle.profiles.iter().any(|p| p.group == "Ops"));
        assert!(
            !text.lines().any(|l| l.trim_start().starts_with("password")),
            "导出文件不能出现密码字段/值"
        );
        assert!(text.contains("[[vault_refs]]"), "Vault 引用必须单独标注");
    }

    #[test]
    fn bundle_import_renames_duplicates_skips_bad_and_rejects_future_version() {
        let bundle = ProfileBundle {
            profiles: vec![
                Profile {
                    name: "work".into(),
                    group: "Team".into(),
                    shell: "/bin/zsh".into(),
                    ..Profile::default()
                },
                // 故意留一个校验不过的 SSH Profile：导入应只跳过这一条并报告原因。
                Profile {
                    name: "broken-ssh".into(),
                    kind: "ssh".into(),
                    host: String::new(),
                    user: String::new(),
                    ..Profile::default()
                },
            ],
            ..ProfileBundle::default()
        };
        let text = toml::to_string_pretty(&bundle).unwrap();

        let mut target = ProfileStore::default();
        target
            .add(Profile {
                name: "work".into(),
                ..Profile::default()
            })
            .unwrap();
        let report = import_bundle(&text, &mut target).expect("合法导出文件应能导入");
        assert_eq!(report.added, 1);
        assert_eq!(report.renamed, 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].0, "broken-ssh");
        assert_eq!(target.profiles.len(), 2);
        let imported = target
            .profiles
            .iter()
            .find(|p| p.name == "work (copy 1)")
            .unwrap();
        assert_eq!(imported.group, "Team");
        assert_eq!(imported.shell, "/bin/zsh");
        assert!(!imported.save_password);

        // 未来版本 / 错误 format：整体拒绝且不动 store。
        let before = target.profiles.len();
        let future = text.replace("version = 1", "version = 99");
        let err = import_bundle(&future, &mut target).unwrap_err();
        assert!(err.contains("版本"), "{err}");
        let wrong = text.replace(BUNDLE_FORMAT, "some.other.format");
        let err = import_bundle(&wrong, &mut target).unwrap_err();
        assert!(err.contains("不是 xtervo"), "{err}");
        assert_eq!(target.profiles.len(), before, "拒绝路径不能部分写入");
    }
}
