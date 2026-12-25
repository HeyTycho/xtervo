// SPDX-License-Identifier: GPL-3.0-only
//! 单进程多窗口的运行时边界。
//!
//! 本模块只负责**所有权与路由**，不实现终端/UI：
//!
//! ```text
//! WindowRegistry
//!   WindowId(1) -> WindowRuntime { MainWindow, Rc<RefCell<AppState>> }
//!   WindowId(2) -> WindowRuntime { ... }
//!   SharedServices { Config / Theme / PluginHost / MCP / Session / Vault }
//! ```
//!
//! 线程模型：`WindowRegistry`、`WindowRuntime`、`SharedServices` 都只在 Slint UI
//! 线程创建和访问。PTY、插件 supervisor、MCP socket 线程不直接访问这里；它们
//! 通过既有 channel / `invoke_from_event_loop` 回到 UI 线程。
//!
//! `window_id` 是**显式**的：新代码应使用 [`with_window`]，旧代码的
//! [`crate::with_app`] 只在回调作用域内回退到“当前窗口”，不再假设进程里只有
//! 一个全局 `AppState`。

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::config::Config;
use crate::config_watch::ConfigWatcher;
use crate::mcp::McpRuntime;
use crate::plugin_v3::PluginStore;
use crate::profile::ProfileStore;
use crate::session;
use crate::session::{SnapshotV2, WindowGeometry, WindowSnapshot};
use crate::session_autosave::{self, SessionWriteCoordinator};
use crate::themes::ThemeRegistry;
use crate::vault::Vault;
use crate::workspaces::WorkspaceStore;
use slint::ComponentHandle;

use crate::AppState;

/// 进程内窗口身份。primary 从 1 开始单调递增，关闭后不复用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(u64);

impl WindowId {
    /// WindowRegistry 的首个窗口。
    pub const FIRST: Self = Self(1);

    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "window-{}", self.0)
    }
}

/// 单调递增的 WindowId 分配器；不回收 id，避免旧回调/插件消息误命中新窗口。
#[derive(Debug, Default)]
pub struct WindowIdAllocator {
    next: u64,
}

impl WindowIdAllocator {
    pub fn new() -> Self {
        Self { next: 1 }
    }

    pub fn take(&mut self) -> WindowId {
        let id = WindowId(self.next.max(1));
        self.next = id.0.saturating_add(1);
        id
    }

    /// 测试/恢复路径：保证后续 `take` 不会低于已知 id。
    pub fn observe(&mut self, id: WindowId) {
        self.next = self.next.max(id.0.saturating_add(1));
    }
}

/// UI 线程内的共享服务句柄。
///
/// 使用 `Rc<RefCell<T>>` 保证同一份状态。访问必须走 [`Self::with`] /
/// [`Self::with_mut`]（短借用）或 [`Self::borrow`] / [`Self::borrow_mut`]
/// （显式 guard）；**不再实现 `Deref/DerefMut`**，避免从 `Rc::as_ptr` 造出
/// 可重叠的 `&T`/`&mut T`（未定义行为）。
///
/// 这不是 `Send/Sync` 类型：后台线程必须走 channel / UI 回调。
pub struct Shared<T> {
    inner: Rc<RefCell<T>>,
}

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self {
            inner: Rc::new(RefCell::new(value)),
        }
    }

    pub fn clone_handle(&self) -> Self {
        Self {
            inner: Rc::clone(&self.inner),
        }
    }

    pub fn replace(&self, value: T) -> T {
        std::mem::replace(&mut *self.inner.borrow_mut(), value)
    }

    /// 显式只读 guard；调用方负责不要在同线程再 `borrow_mut`。
    pub fn borrow(&self) -> Ref<'_, T> {
        self.inner.borrow()
    }

    /// 显式可变 guard；调用方负责不要在同线程再 `borrow`。
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        self.inner.borrow_mut()
    }

    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.inner.borrow())
    }

    pub fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut self.inner.borrow_mut())
    }

    /// 诊断用地址，不暴露内容。
    pub fn identity(&self) -> usize {
        Rc::as_ptr(&self.inner) as usize
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        self.clone_handle()
    }
}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.borrow().fmt(f)
    }
}

impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

/// 会话写盘状态：由 SharedServices 唯一持有，所有窗口共享。
pub struct SessionService {
    /// 最近一次成功写盘的 v2 快照；用于避免每 2s 重复写盘。
    pub last_snapshot: Option<SnapshotV2>,
    /// Restart Session 已写好快照并拉起子进程：退出钩子不要覆盖。
    pub restarting: bool,
    /// 快照写入者是否 primary（子窗口进程不写 marker/文件）。
    pub writer: bool,
    /// 启动恢复期间抑制 autosave，避免半恢复布局覆盖磁盘上的原快照。
    pub restoring: bool,
    /// 整次会话恢复（所有窗口/标签/leaf）共享的 32 MiB 解压剩余额度。
    pub restore_decode_remaining: usize,
    /// session 写盘顺序/后台 scrollback 捕获槽位协调器（可克隆 Arc 传入后台线程）。
    pub write_coordinator: Arc<SessionWriteCoordinator>,
    /// 上一轮后台 scrollback autosave 的启动时间（仅 UI 线程限频使用）。
    pub scrollback_autosave_last: Option<Instant>,
}

impl Default for SessionService {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SessionService {
    pub fn new(writer: bool) -> Self {
        Self {
            last_snapshot: None,
            restarting: false,
            writer,
            restoring: false,
            restore_decode_remaining: session::MAX_SCROLLBACK_DECOMPRESSED_BYTES_PER_SESSION,
            write_coordinator: Arc::new(SessionWriteCoordinator::new()),
            scrollback_autosave_last: None,
        }
    }
}

/// 每用户只应有一份的服务。窗口只持有句柄，不拥有生命周期。
pub struct SharedServices {
    /// 唯一配置对象；外部 config.toml 热更新直接替换它，所有窗口立即可见。
    pub cfg: Shared<Config>,
    pub themes: Shared<ThemeRegistry>,
    /// 插件宿主：每个插件一个子进程，与窗口数无关。
    pub plugins: Shared<PluginStore>,
    /// Vault 解锁状态：一次解锁，所有窗口共享。
    pub vault: Shared<Vault>,
    /// profile 列表：同一份数据，避免两个窗口各自 save 覆盖。
    pub profiles: Shared<ProfileStore>,
    /// 命名 Workspace：同一份数据，避免两个窗口各自 load/save 互相覆盖。
    pub workspaces: Shared<WorkspaceStore>,
    /// MCP 只有一个 runtime/socket/token；`Arc` 供 socket 线程持有。
    pub mcp: Arc<McpRuntime>,
    pub session: Shared<SessionService>,
    /// 外部 config.toml 监听器。生命周期属于服务层而不是某个窗口：primary
    /// 关闭后只要还有窗口存活，热更新就必须继续工作。
    config_watcher: RefCell<Option<ConfigWatcher>>,
    /// 2s autosave 计时器。同样属于服务层：primary 的 AppState 被 drop 后，
    /// 剩余窗口仍要持续写多窗口布局。
    session_timer: RefCell<Option<slint::Timer>>,
    /// 全进程唯一 PaneId 分配器。插件/MCP/session 都靠 PaneId 路由，不能让
    /// 每个窗口各自从 1 开始（否则 window_id+pane_id 仍然撞车）。
    next_pane_id: Cell<u64>,
}

impl SharedServices {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        themes: ThemeRegistry,
        plugins: PluginStore,
        vault: Vault,
        profiles: ProfileStore,
        workspaces: WorkspaceStore,
        mcp: Arc<McpRuntime>,
        session: SessionService,
    ) -> Self {
        Self {
            cfg: Shared::new(cfg),
            themes: Shared::new(themes),
            plugins: Shared::new(plugins),
            vault: Shared::new(vault),
            profiles: Shared::new(profiles),
            workspaces: Shared::new(workspaces),
            mcp,
            session: Shared::new(session),
            config_watcher: RefCell::new(None),
            session_timer: RefCell::new(None),
            next_pane_id: Cell::new(1),
        }
    }

    /// 启动 2s 会话 autosave。计时器由 SharedServices 持有，因此 primary
    /// 窗口关闭、只剩 second 时仍然继续写盘。
    pub fn start_session_autosave(&self) {
        if self.session_timer.borrow().is_some() {
            return;
        }
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            autosave_session_tick,
        );
        *self.session_timer.borrow_mut() = Some(timer);
        eprintln!("[session] autosave 已启动（SharedServices，2s）");
    }

    pub fn stop_session_autosave(&self) {
        self.session_timer.borrow_mut().take();
    }

    /// config.toml 监听器归服务层所有；primary 的 AppState 不持有它。
    pub fn set_config_watcher(&self, watcher: ConfigWatcher) {
        *self.config_watcher.borrow_mut() = Some(watcher);
    }

    pub fn stop_config_watcher(&self) {
        self.config_watcher.borrow_mut().take();
    }

    /// 分配全进程唯一的 PaneId；不复用，避免旧事件/插件消息命中新 pane。
    pub fn alloc_pane_id(&self) -> u64 {
        let id = self.next_pane_id.get().max(1);
        self.next_pane_id.set(id.saturating_add(1));
        id
    }

    /// 诊断身份：确认两个窗口拿到的是同一份服务，而不是各自 load 的副本。
    pub fn identities(&self) -> serde_json::Value {
        serde_json::json!({
            "cfg": self.cfg.identity(),
            "themes": self.themes.identity(),
            "plugins": self.plugins.identity(),
            "vault": self.vault.identity(),
            "profiles": self.profiles.identity(),
            "mcp": Arc::as_ptr(&self.mcp) as usize,
            "session": self.session.identity(),
        })
    }
}

/// 一个窗口拥有的运行时。关闭窗口时 drop 它，不得 drop SharedServices。
pub struct WindowRuntime {
    pub id: WindowId,
    pub ui: crate::MainWindow,
    pub state: Rc<RefCell<AppState>>,
    /// 该窗口的 Slint Timer。必须和窗口同生命周期，不能只放在 main 的局部变量里。
    pub timers: RefCell<Vec<slint::Timer>>,
    /// 窗口标题（session/插件路由用；不依赖 winit title 读回）。
    pub title: RefCell<String>,
    /// 最近一次聚焦的 pane，供 `pane-focus` 事件/MCP 缺省窗口使用。
    pub last_focused_pane: Cell<Option<crate::workspace::PaneId>>,
}

impl WindowRuntime {
    pub fn new(
        id: WindowId,
        ui: crate::MainWindow,
        state: Rc<RefCell<AppState>>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            id,
            ui,
            state,
            timers: RefCell::new(Vec::new()),
            title: RefCell::new(title.into()),
            last_focused_pane: Cell::new(None),
        }
    }

    pub fn keep_timer(&self, timer: slint::Timer) {
        self.timers.borrow_mut().push(timer);
    }

    pub fn geometry(&self) -> WindowGeometry {
        let size = self.ui.window().size();
        let position_known = crate::platform::caps().window_positioning;
        let position = self.ui.window().position();
        let scale_factor = self.ui.window().scale_factor();
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        WindowGeometry {
            // Wayland 的 position() 恒为 (0,0)；写 position_known=false，恢复端
            // 只恢复尺寸，避免污染下一次 X11 会话的位置。
            x: if position_known { position.x } else { 0 },
            y: if position_known { position.y } else { 0 },
            w: size.width,
            h: size.height,
            position_known,
            scale_factor,
        }
    }

    /// 收集该窗口的 session 快照纯数据部分（只布局，不含滚动历史）。
    pub fn snapshot(&self, state: &AppState) -> WindowSnapshot {
        WindowSnapshot {
            id: self.id.get(),
            geometry: self.geometry(),
            maximized: state.window_maximized,
            active_tab: state.ws.active,
            tabs: crate::capture_tabs_snapshot(state),
        }
    }
}

/// 窗口注册表。只有 primary 进程/UI 线程持有一份。
pub struct WindowRegistry {
    ids: WindowIdAllocator,
    windows: HashMap<WindowId, Rc<WindowRuntime>>,
    /// 最近聚焦/最近创建的窗口；旧回调的缺省路由。
    active: Option<WindowId>,
    /// 创建顺序，session 恢复/诊断输出稳定。
    order: Vec<WindowId>,
    pub shared: Rc<SharedServices>,
}

impl WindowRegistry {
    pub fn new(shared: Rc<SharedServices>) -> Self {
        Self {
            ids: WindowIdAllocator::new(),
            windows: HashMap::new(),
            active: None,
            order: Vec::new(),
            shared,
        }
    }

    pub fn allocate_id(&mut self) -> WindowId {
        self.ids.take()
    }

    pub fn insert(&mut self, runtime: WindowRuntime) -> Result<WindowId, String> {
        let id = runtime.id;
        if self.windows.contains_key(&id) {
            return Err(format!("duplicate {id}"));
        }
        self.ids.observe(id);
        self.windows.insert(id, Rc::new(runtime));
        self.order.push(id);
        if self.active.is_none() {
            self.active = Some(id);
        }
        Ok(id)
    }

    pub fn get(&self, id: WindowId) -> Option<Rc<WindowRuntime>> {
        self.windows.get(&id).cloned()
    }

    pub fn remove(&mut self, id: WindowId) -> Option<Rc<WindowRuntime>> {
        let runtime = self.windows.remove(&id)?;
        self.order.retain(|other| *other != id);
        if self.active == Some(id) {
            self.active = self.order.last().copied();
        }
        Some(runtime)
    }

    pub fn set_active(&mut self, id: WindowId) -> bool {
        if !self.windows.contains_key(&id) {
            return false;
        }
        self.active = Some(id);
        true
    }

    pub fn active(&self) -> Option<WindowId> {
        self.active
    }

    /// 创建顺序中的第一个窗口（primary）。旧 `with_app` 在没有回调作用域时
    /// 固定回退到它，而不是猜“当前活动窗口”。
    pub fn primary_id(&self) -> Option<WindowId> {
        self.order.first().copied()
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    #[allow(dead_code)] // registry 完整性 API；测试/后续控制面使用
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn ids(&self) -> Vec<WindowId> {
        self.order.clone()
    }

    pub fn runtimes(&self) -> Vec<Rc<WindowRuntime>> {
        self.order
            .iter()
            .filter_map(|id| self.windows.get(id).cloned())
            .collect()
    }

    pub fn shared(&self) -> Rc<SharedServices> {
        Rc::clone(&self.shared)
    }
}

thread_local! {
    static REGISTRY: RefCell<Option<Rc<RefCell<WindowRegistry>>>> =
        const { RefCell::new(None) };
    /// 当前 UI 回调所属窗口。`with_state` 进入时设置，退出时恢复，
    /// 让回调内部调用的旧 `with_app` 也路由到正确窗口。
    static CURRENT_WINDOW: Cell<Option<WindowId>> = const { Cell::new(None) };
}

/// 安装/替换本线程的 registry。正常启动只调用一次。
pub fn install_registry(registry: Rc<RefCell<WindowRegistry>>) {
    REGISTRY.with(|slot| {
        *slot.borrow_mut() = Some(registry);
    });
}

pub fn registry() -> Option<Rc<RefCell<WindowRegistry>>> {
    REGISTRY.with(|slot| slot.borrow().clone())
}

/// 当前回调所属窗口（仅 UI 线程）。
pub fn current_window() -> Option<WindowId> {
    CURRENT_WINDOW.with(Cell::get)
}

fn enter_current_window(id: Option<WindowId>) -> WindowScope {
    let previous = CURRENT_WINDOW.with(|slot| slot.replace(id));
    WindowScope { previous }
}

/// 进入/退出窗口作用域；`with_app` 在作用域内优先使用显式窗口。
pub struct WindowScope {
    previous: Option<WindowId>,
}

impl Drop for WindowScope {
    fn drop(&mut self) {
        CURRENT_WINDOW.with(|slot| slot.set(self.previous));
    }
}

/// 显式按 WindowId 路由。`f` 执行期间当前窗口作用域被设为 `id`。
pub fn with_window<R>(id: WindowId, f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    let registry = registry()?;
    let runtime = {
        let guard = registry.borrow();
        guard.get(id)?
    };
    let _scope = enter_current_window(Some(id));
    let state = runtime.state.clone();
    let mut st = match state.try_borrow_mut() {
        Ok(st) => st,
        Err(_) => {
            eprintln!("[runtime] with_window({id}) 重入（AppState 已被借用），忽略本次操作");
            return None;
        }
    };
    Some(f(&mut st))
}

/// 直接按 state 句柄路由（窗口构建/回调注册阶段 registry 尚未查表时使用）。
/// 与 [`with_window`] 一样会设置当前窗口作用域。
pub fn with_state<R>(
    state: &Rc<RefCell<AppState>>,
    f: impl FnOnce(&mut AppState) -> R,
) -> Option<R> {
    let id = state.borrow().window_id;
    let _scope = enter_current_window(Some(id));
    let mut st = match state.try_borrow_mut() {
        Ok(st) => st,
        Err(_) => {
            eprintln!("[runtime] with_state({id}) 重入（AppState 已被借用），忽略本次操作");
            return None;
        }
    };
    Some(f(&mut st))
}

/// 当前/活动窗口；没有显式作用域时回退到 registry.active。
///
/// MCP 的“缺省 window_id = active”用这个；旧 UI 回调不要用它猜窗口。
pub fn with_active_window<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    let id = current_window().or_else(|| registry()?.borrow().active())?;
    with_window(id, f)
}

/// 旧 `with_app` 的确定性回退：回调作用域优先，否则 primary；primary 已关闭
/// 时才落到 active。这样 primary 的旧回调不会在 B 聚焦时误改 B。
pub fn with_primary_window<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    let id = match current_window() {
        Some(id) => id,
        None => {
            let registry = registry()?;
            let guard = registry.borrow();
            guard.primary_id().or_else(|| guard.active())?
        }
    };
    with_window(id, f)
}

/// 对 registry 里每个窗口执行一次；快照/配置广播用。
pub fn with_all_windows(mut f: impl FnMut(WindowId, &mut AppState)) {
    let Some(registry) = registry() else {
        return;
    };
    let ids = registry.borrow().ids();
    for id in ids {
        let _ = with_window(id, |st| f(id, st));
    }
}

/// 按全局唯一 PaneId 找窗口。PTY 后台线程只带 pane id，不能靠“当前活动窗口”。
pub fn window_for_pane(pane: u64) -> Option<WindowId> {
    let registry = registry()?;
    let runtimes = registry.borrow().runtimes();
    for runtime in runtimes {
        let state = runtime.state.clone();
        if state
            .try_borrow()
            .ok()
            .is_some_and(|st| st.panes.contains_key(&pane))
        {
            return Some(runtime.id);
        }
    }
    None
}

/// 记录窗口最近聚焦的 pane（插件 pane-focus / 后续 per-window scope 用）。
pub fn note_pane_focus(id: WindowId, pane: crate::workspace::PaneId) {
    if let Some(registry) = registry() {
        if let Some(runtime) = registry.borrow().get(id) {
            runtime.last_focused_pane.set(Some(pane));
        }
    }
}

/// 设置活动窗口（focus/点击时调用）；返回是否仍存在。
pub fn set_active_window(id: WindowId) -> bool {
    let Some(registry) = registry() else {
        return false;
    };
    let (ok, shared) = {
        let mut registry = registry.borrow_mut();
        let ok = registry.set_active(id);
        (ok, registry.shared())
    };
    if ok {
        // 插件宿主在后台线程解析“缺省 window_id=active”，这里同步一份；
        // 不能让 supervisor 自己猜当前窗口。
        shared.plugins.borrow().set_active_window(Some(id.get()));
        eprintln!("[runtime] active window={id}");
    }
    ok
}

pub fn window_count() -> usize {
    registry().map_or(0, |registry| registry.borrow().len())
}

/// 从 registry 移除窗口并返回其 runtime；调用方负责 hide/drop 顺序。
pub fn remove_window(id: WindowId) -> Option<Rc<WindowRuntime>> {
    let registry = registry()?;
    let (runtime, shared) = {
        let mut registry = registry.borrow_mut();
        let runtime = registry.remove(id);
        let active = registry.active();
        (runtime, (registry.shared(), active))
    };
    if runtime.is_some() {
        let (shared, active) = shared;
        shared
            .plugins
            .borrow()
            .set_active_window(active.map(|id| id.get()));
        shared.plugins.borrow().forget_window(id.get());
        eprintln!("[runtime] closed {id}（remaining={}）", window_count());
    }
    runtime
}

/// 所有窗口的 pane id 并集；GPU retain 必须用它，不能只看当前窗口。
pub fn all_pane_ids() -> Vec<u64> {
    let mut out = Vec::new();
    with_all_windows(|_id, st| out.extend(st.panes.keys().copied()));
    out
}

/// 所有窗口的 session 快照（按 WindowId 排序）。
///
/// 只收集纯数据；不写盘、不校验。调用方必须确保没有窗口正处于 `&mut
/// AppState` 借用中（timer / 事件循环回调之外），否则该窗口会被 `try_borrow`
/// 跳过。窗口关闭/新建后的保存都通过 `invoke_from_event_loop` 延迟到借用之外。
pub fn capture_snapshot_v2() -> SnapshotV2 {
    capture_snapshot_v2_with_scrollback(None)
}

/// 手动 Restart Session 的捕获计划：UI 线程只快速收集布局 + 每个 leaf 的
/// `ScrollbackExportHandle`，真正的 actor 导出/编码/保存由后台线程消费它。
///
/// `snapshot` 只包含可恢复窗口（排序 + active_tab clamp）；`export_handles`
/// 与 `snapshot.windows` 同序，每个窗口的 tabs 与叶子前序一致。
pub struct RestartCapturePlan {
    pub snapshot: SnapshotV2,
    pub export_handles: Vec<crate::scrollback_capture::WindowExportHandles>,
}

/// 无当前借用窗口时捕获（退出路径/测试）。
pub fn capture_restart_plan(collect_handles: bool) -> RestartCapturePlan {
    capture_restart_plan_inner(None, None, true, collect_handles)
}

/// 在某个窗口的 `with_app` 借用内捕获计划：当前窗口 `AppState` 已被可变
/// 借用，不能 `try_borrow`，必须显式传入，否则会漏掉触发 Restart 的窗口。
pub fn capture_restart_plan_with_window(
    current_id: WindowId,
    current: &AppState,
    collect_handles: bool,
) -> RestartCapturePlan {
    capture_restart_plan_inner(Some(current_id), Some(current), true, collect_handles)
}

fn capture_restart_plan_inner(
    current_id: Option<WindowId>,
    current: Option<&AppState>,
    restorable_only: bool,
    collect_handles: bool,
) -> RestartCapturePlan {
    let Some(registry) = registry() else {
        return RestartCapturePlan {
            snapshot: SnapshotV2::default(),
            export_handles: Vec::new(),
        };
    };
    type TabHandles = Vec<Vec<Option<crate::scrollback_capture::LeafExportHandle>>>;
    let mut entries: Vec<(WindowSnapshot, TabHandles)> = Vec::new();
    for runtime in registry.borrow().runtimes() {
        if current_id == Some(runtime.id) {
            let Some(state) = current else { continue };
            let (tabs, handles) =
                crate::capture_tabs_layout_and_handles_opt(state, collect_handles);
            entries.push((
                WindowSnapshot {
                    id: runtime.id.get(),
                    geometry: runtime.geometry(),
                    maximized: state.window_maximized,
                    active_tab: state.ws.active,
                    tabs,
                },
                handles,
            ));
            continue;
        }
        let state = runtime.state.clone();
        match state.try_borrow() {
            Ok(st) => {
                let (tabs, handles) =
                    crate::capture_tabs_layout_and_handles_opt(&st, collect_handles);
                entries.push((
                    WindowSnapshot {
                        id: runtime.id.get(),
                        geometry: runtime.geometry(),
                        maximized: st.window_maximized,
                        active_tab: st.ws.active,
                        tabs,
                    },
                    handles,
                ));
            }
            Err(_) => eprintln!("[session] capture 跳过 {}（AppState 正被借用）", runtime.id),
        };
    }
    if restorable_only {
        entries.retain(|(window, _)| window.is_restorable());
        for (window, _) in &mut entries {
            window.active_tab = window.clamped_active_tab();
        }
    }
    entries.sort_by_key(|(window, _)| window.id);
    let windows: Vec<WindowSnapshot> = entries.iter().map(|(window, _)| window.clone()).collect();
    let snapshot = SnapshotV2::new(windows);
    let export_handles = entries
        .into_iter()
        .map(
            |(window, tabs)| crate::scrollback_capture::WindowExportHandles {
                window_id: window.id,
                tabs,
            },
        )
        .collect();
    RestartCapturePlan {
        snapshot,
        export_handles,
    }
}

/// [`capture_snapshot_v2`] 的可选滚动历史版本。
///
/// `scrollback_lines=Some(n)` 只在退出/手动保存时使用；整批在
/// `EXPORT_WAIT_BUDGET` 内有界完成（不按 pane 串行 2s），窗口共享会话 cell
/// 预算且每个请求按剩余 leaf 预留额度。autosave 传 None，仍是纯布局、零 actor 等待。
pub fn capture_snapshot_v2_with_scrollback(scrollback_lines: Option<usize>) -> SnapshotV2 {
    let mut plan = capture_restart_plan_inner(None, None, false, scrollback_lines.is_some());
    if let Some(lines) = scrollback_lines {
        let summary = crate::scrollback_capture::fill_snapshot_scrollbacks(
            &mut plan.snapshot,
            &plan.export_handles,
            lines,
            crate::scrollback_capture::EXPORT_WAIT_BUDGET,
        );
        if summary.exported + summary.dropped > 0 {
            eprintln!(
                "[session] scrollback 捕获: exported={} dropped={} timed_out={}",
                summary.exported, summary.dropped, summary.timed_out
            );
        }
    }
    plan.snapshot
}

/// 可恢复的快照：只有带 Tab 的窗口，active_tab 已 clamp。
pub fn capture_restorable_snapshot_v2() -> SnapshotV2 {
    restorable_snapshot(capture_snapshot_v2())
}

/// 可恢复快照的滚动历史版本（退出/手动保存专用）。
pub fn capture_restorable_snapshot_v2_with_scrollback(
    scrollback_lines: Option<usize>,
) -> SnapshotV2 {
    restorable_snapshot(capture_snapshot_v2_with_scrollback(scrollback_lines))
}

/// 在某个窗口的 `with_app` 借用内捕获全量快照。
///
/// 当前窗口的 `AppState` 已经被可变借用，不能再 `try_borrow`；调用方把 `st`
/// 传进来，其余窗口正常采集。Restart Session 必须用这个版本，否则会漏掉
/// 正在触发菜单的那个 primary 窗口。
pub fn capture_restorable_snapshot_v2_with_window(
    current_id: WindowId,
    current: &AppState,
) -> SnapshotV2 {
    capture_restorable_snapshot_v2_with_window_and_scrollback(current_id, current, None)
}

/// [`capture_restorable_snapshot_v2_with_window`] 的可选滚动历史版本。
pub fn capture_restorable_snapshot_v2_with_window_and_scrollback(
    current_id: WindowId,
    current: &AppState,
    scrollback_lines: Option<usize>,
) -> SnapshotV2 {
    let mut plan = capture_restart_plan_inner(
        Some(current_id),
        Some(current),
        false,
        scrollback_lines.is_some(),
    );
    if let Some(lines) = scrollback_lines {
        crate::scrollback_capture::fill_snapshot_scrollbacks(
            &mut plan.snapshot,
            &plan.export_handles,
            lines,
            crate::scrollback_capture::EXPORT_WAIT_BUDGET,
        );
    }
    restorable_snapshot(plan.snapshot)
}

fn restorable_snapshot(mut snap: SnapshotV2) -> SnapshotV2 {
    snap.windows.retain(WindowSnapshot::is_restorable);
    for window in &mut snap.windows {
        window.active_tab = window.clamped_active_tab();
    }
    snap
}

fn session_save_allowed(shared: &SharedServices) -> bool {
    let (writer, restarting, restoring) = shared
        .session
        .with(|s| (s.writer, s.restarting, s.restoring));
    writer && !restarting && !restoring && shared.cfg.with(|cfg| cfg.restore_session_on_startup)
}

/// 立即保存一次多窗口快照。`force=false` 时和上次成功快照相同就不写。
///
/// 只由 writer（primary 进程）调用；所有窗口共享同一份 SharedServices，所以
/// primary 关闭后剩余窗口仍能继续保存。写盘走 `session::save_v2`，保留
/// tmp+fsync+rename 与上一代 `.bak`。
pub fn save_session_snapshot(reason: &str, force: bool) -> bool {
    save_session_snapshot_with_scrollback(reason, force, None)
}

/// [`save_session_snapshot`] 的滚动历史版本。
///
/// `scrollback_lines=Some(n)` 只由退出/手动保存传入；autosave 保持 None（布局
/// 每 2s 同步写盘，周期 scrollback 由独立后台 worker 在有界预算内完成）。
///
/// 所有写盘都经过 [`SessionWriteCoordinator`]：
/// - 布局变化/最终保存会推进 generation，作废较慢的在途后台 scrollback 快照；
/// - 非最终 2s 布局 autosave 用 try-lock，后台写盘占用时跳过并在下一拍重试，
///   绝不阻塞 UI；
/// - 最终保存（`force`/带 scrollback 的退出保存）阻塞取得写锁，保证最后落盘
///   的是最新完整快照；
/// - `last_snapshot` 只保存布局投影，后台 v3 快照落盘后不会被下一拍 2s
///   autosave 误判为“布局变化”而用布局-only 覆盖。
pub fn save_session_snapshot_with_scrollback(
    reason: &str,
    force: bool,
    scrollback_lines: Option<usize>,
) -> bool {
    let Some(registry) = registry() else {
        return false;
    };
    let shared = registry.borrow().shared();
    if !session_save_allowed(&shared) {
        return false;
    }
    let coordinator = shared
        .session
        .with(|session| Arc::clone(&session.write_coordinator));
    let final_save = force || scrollback_lines.is_some();
    if final_save {
        // 退出/带历史的最终保存先作废旧后台快照，保证最终写入不被迟到快照覆盖。
        coordinator.bump_generation();
    }
    let snapshot = capture_restorable_snapshot_v2_with_scrollback(scrollback_lines);
    if snapshot.windows.is_empty() {
        if reason == "exit" {
            let _guard = coordinator.lock_writes();
            coordinator.bump_generation();
            session::clear();
            eprintln!("[session] {reason}: 没有可保存的窗口，已清除旧快照");
        }
        return false;
    }
    let layout_key = snapshot.layout_only();
    if !force {
        let unchanged = shared
            .session
            .with(|session| session.last_snapshot.as_ref() == Some(&layout_key));
        if unchanged {
            return true;
        }
        // 布局有变化：立刻让旧代后台 scrollback 快照失效，即使本轮写盘因后台
        // 占用被跳过，也不会让旧布局稍后盖回磁盘。
        coordinator.bump_generation();
    }
    let _write_guard = if final_save {
        coordinator.lock_writes()
    } else {
        match coordinator.try_lock_writes() {
            Some(guard) => guard,
            None => {
                eprintln!("[session] {reason}: 后台写盘进行中，跳过本轮布局保存（下一拍重试）");
                return false;
            }
        }
    };
    match session::save_v2(&snapshot) {
        Ok(path) => {
            let windows = snapshot.windows.len();
            let tabs: usize = snapshot.windows.iter().map(|w| w.tabs.len()).sum();
            let autosave_scrollback_due = scrollback_lines.is_none()
                && shared.cfg.with(|cfg| cfg.effective_autosave_scrollback());
            shared.session.with_mut(|session| {
                session.last_snapshot = Some(layout_key);
                if autosave_scrollback_due {
                    // 布局变化后让下一拍尽快后台刷新 scrollback，缩短布局-only 窗口。
                    session.scrollback_autosave_last = None;
                }
            });
            eprintln!(
                "[session] {reason}: 已保存 {}（{} 个窗口 / {} 个标签）",
                path.display(),
                windows,
                tabs
            );
            true
        }
        Err(error) => {
            eprintln!("[session] {reason}: 保存失败（保留旧快照与 .bak）: {error}");
            false
        }
    }
}

/// 恢复完成后的“消费快照”写：忽略 `restore_session_on_startup` 门禁，
/// 用当前恢复出的布局原子覆盖旧快照（save_v2 会保留上一代 `.bak`）。
/// 写失败时**不**删除旧快照：宁可下次再恢复一次，也不能把唯一布局删掉。
pub fn save_session_snapshot_after_restore(reason: &str) -> bool {
    let Some(registry) = registry() else {
        return false;
    };
    let shared = registry.borrow().shared();
    let snapshot = capture_restorable_snapshot_v2();
    if snapshot.windows.is_empty() {
        return false;
    }
    let coordinator = shared
        .session
        .with(|session| Arc::clone(&session.write_coordinator));
    coordinator.bump_generation();
    let layout_key = snapshot.layout_only();
    match session_autosave::commit_snapshot_forced(
        &coordinator,
        &snapshot,
        &session::snapshot_path(),
    ) {
        Ok(path) => {
            let windows = snapshot.windows.len();
            let tabs: usize = snapshot.windows.iter().map(|w| w.tabs.len()).sum();
            shared.session.with_mut(|session| {
                session.last_snapshot = Some(layout_key);
                session.scrollback_autosave_last = None;
            });
            eprintln!(
                "[session] {reason}: 已保存 {}（{} 个窗口 / {} 个标签）",
                path.display(),
                windows,
                tabs
            );
            true
        }
        Err(error) => {
            eprintln!("[session] {reason}: 保存失败，保留旧快照: {error}");
            false
        }
    }
}

/// 作废在途后台 scrollback autosave（配置关闭/开始重启/退出时调用）。
pub fn invalidate_scrollback_autosave(shared: &SharedServices) {
    shared
        .session
        .with(|session| session.write_coordinator.bump_generation());
}

/// 重置后台 scrollback autosave 的间隔计时（开关切换/恢复后调用，让新配置
/// 尽快生效，而不必等满一个周期）。
pub fn reset_scrollback_autosave_schedule(shared: &SharedServices) {
    shared.session.with_mut(|session| {
        session.scrollback_autosave_last = None;
    });
}

fn autosave_session_tick() {
    // 2s 布局 autosave 行为保持不变（关闭 autosave_scrollback 时与旧版完全一致）。
    let _ = save_session_snapshot("autosave", false);
    maybe_schedule_scrollback_autosave();
}

/// 在有界间隔内启动一轮后台 scrollback autosave（只由 UI 线程的 2s timer 调用）。
///
/// - 需要 `restore_scrollback && autosave_scrollback` 且 session autosave 允许写盘；
/// - 上一轮仍在捕获/写盘时通过 [`SessionWriteCoordinator`] 跳过，不堆积任务；
/// - 只在 UI 线程收集布局 + 可跨线程导出句柄（不等待 actor），导出/编码/写盘
///   全部在后台线程；
/// - 捕获时记录 generation，写入前由 [`session_autosave::commit_scrollback_snapshot_to`]
///   校验，期间布局若有更新则丢弃过期快照。
fn maybe_schedule_scrollback_autosave() {
    let Some(registry) = registry() else {
        return;
    };
    let shared = registry.borrow().shared();
    if !session_save_allowed(&shared) {
        return;
    }
    let Some(history_lines) = shared.cfg.with(|cfg| {
        cfg.effective_autosave_scrollback()
            .then(|| cfg.effective_restore_scrollback_lines())
    }) else {
        return;
    };
    let now = Instant::now();
    let due = shared.session.with(|session| {
        session.scrollback_autosave_last.is_none_or(|last| {
            now.saturating_duration_since(last) >= session_autosave::SCROLLBACK_AUTOSAVE_INTERVAL
        })
    });
    if !due {
        return;
    }
    let coordinator = shared
        .session
        .with(|session| Arc::clone(&session.write_coordinator));
    let Some(permit) = coordinator.try_begin_scrollback_capture() else {
        eprintln!(
            "[session] {}: 上一轮捕获仍在运行，跳过本轮",
            session_autosave::SCROLLBACK_AUTOSAVE_REASON
        );
        return;
    };
    // 只收集布局 + 可跨线程句柄；不调用任何 actor 同步导出。
    let plan = capture_restart_plan_inner(None, None, true, true);
    if plan.snapshot.windows.is_empty() {
        return;
    }
    let generation = coordinator.generation();
    let path = session::snapshot_path();
    let window_count = plan.snapshot.windows.len();
    let tab_count: usize = plan.snapshot.windows.iter().map(|w| w.tabs.len()).sum();
    shared.session.with_mut(|session| {
        session.scrollback_autosave_last = Some(now);
    });
    match session_autosave::spawn_scrollback_autosave(
        permit,
        coordinator,
        generation,
        plan.snapshot,
        plan.export_handles,
        history_lines,
        path,
    ) {
        Ok(_join) => eprintln!(
            "[session] {}: 已启动后台捕获（windows={} tabs={} lines={} generation={} interval={}s）",
            session_autosave::SCROLLBACK_AUTOSAVE_REASON,
            window_count,
            tab_count,
            history_lines,
            generation,
            session_autosave::SCROLLBACK_AUTOSAVE_INTERVAL.as_secs()
        ),
        Err(error) => eprintln!(
            "[session] {}: 后台线程启动失败: {error}",
            session_autosave::SCROLLBACK_AUTOSAVE_REASON
        ),
    }
}

/// 正常退出/最后一个窗口关闭时调用：强制写一次，没有窗口则清旧快照。
///
/// opt-in `restore_scrollback=true` 时在这里导出屏幕/历史（v3）；否则与旧版
/// 完全相同，只写布局。`restore_scrollback_lines=0` 表示只保存可见屏。
pub fn save_session_on_exit() {
    let Some(registry) = registry() else {
        return;
    };
    let scrollback_lines = {
        let shared = registry.borrow().shared();
        configured_scrollback_lines(&shared)
    };
    let _ = save_session_snapshot_with_scrollback("exit", true, scrollback_lines);
}

/// 当前配置下退出捕获要包含多少历史行；`None` = 保持旧的布局-only 行为。
fn configured_scrollback_lines(shared: &SharedServices) -> Option<usize> {
    shared.cfg.with(|cfg| {
        cfg.restore_scrollback
            .then(|| cfg.effective_restore_scrollback_lines())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_store_is_shared_between_window_handles() {
        let store = Shared::new(WorkspaceStore::default());
        let a = store.clone_handle();
        let b = store.clone_handle();
        a.with_mut(|s| {
            s.workspaces.push(crate::workspaces::Workspace {
                name: "shared".into(),
                ..Default::default()
            })
        });
        assert_eq!(b.with(|s| s.workspaces.len()), 1);
        assert_eq!(b.with(|s| s.workspaces[0].name.clone()), "shared");
    }

    #[test]
    fn window_ids_start_at_one_and_never_reuse() {
        let mut ids = WindowIdAllocator::new();
        assert_eq!(ids.take(), WindowId::FIRST);
        let second = ids.take();
        assert_eq!(second, WindowId(2));
        // observe 只能把水位抬高，不能把已分配的 id 再发一次。
        ids.observe(WindowId(10));
        assert_eq!(ids.take(), WindowId(11));
    }

    #[test]
    fn shared_handles_point_at_one_value() {
        let a = Shared::new(41u32);
        let b = a.clone_handle();
        b.with_mut(|value| *value += 1);
        assert_eq!(*a.borrow(), 42);
        assert_eq!(a.identity(), b.identity());
        let replaced = a.replace(7);
        assert_eq!(replaced, 42);
        assert_eq!(*b.borrow(), 7);
    }

    #[test]
    fn window_scope_nests_and_restores() {
        assert_eq!(current_window(), None);
        {
            let _outer = enter_current_window(Some(WindowId(3)));
            assert_eq!(current_window(), Some(WindowId(3)));
            {
                let _inner = enter_current_window(Some(WindowId(9)));
                assert_eq!(current_window(), Some(WindowId(9)));
            }
            assert_eq!(current_window(), Some(WindowId(3)));
        }
        assert_eq!(current_window(), None);
    }

    #[test]
    fn session_service_starts_clean() {
        let session = SessionService::new(true);
        assert!(session.writer);
        assert!(!session.restarting);
        assert!(!session.restoring);
        assert!(session.last_snapshot.is_none());
        assert_eq!(
            session.restore_decode_remaining,
            session::MAX_SCROLLBACK_DECOMPRESSED_BYTES_PER_SESSION
        );
        assert!(!session.write_coordinator.scrollback_capture_running());
        assert!(session.scrollback_autosave_last.is_none());
    }
}
