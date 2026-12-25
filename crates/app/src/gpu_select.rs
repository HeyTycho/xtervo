// SPDX-License-Identifier: GPL-3.0-only
//! WGPU adapter preflight for the default GPU-native path.
//!
//! Two real-world failure modes on hybrid-GPU Linux are handled before Slint
//! asks wgpu to initialize its window surface:
//!
//! 1. `WGPU_ADAPTER_NAME` set to a name that matches no adapter. wgpu 30's
//!    `initialize_adapter_from_env` panics on `expect(...)`; we validate the
//!    name by enumerating adapters ourselves and clear the variable with a
//!    clear log so the default selection can proceed (or fail over cleanly).
//! 2. Selecting a GPU with no connected display on Wayland (for example an
//!    AMD Raphael iGPU while the display connector is wired to an NVIDIA
//!    RTX). wgpu reports the adapter as surface-capable but Cogl/dmabuf
//!    import + `Surface::configure` then fail/panic with
//!    "Surface does not support the adapter's queue family". We map the
//!    selected adapter's PCI identity to `/sys/class/drm/card*` connected
//!    connectors and fall back CPU/Skia instead of trying that adapter.
//!
//! The decision helpers are pure so they can be unit tested without a GPU or
//! sysfs; the runtime preflight only runs when the app is about to request
//! Slint's WGPU30 renderer.

use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};

use slint::wgpu_30::wgpu;

/// Identity subset of `wgpu::AdapterInfo` needed for validation and display
/// GPU matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AdapterIdentity {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub pci_bus_id: String,
    pub is_cpu: bool,
}

/// One DRM card parsed from `/sys/class/drm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DrmCard {
    pub card: String,
    pub pci_bus_id: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// Names of connectors whose sysfs `status` is `connected`.
    pub connected_connectors: Vec<String>,
}

impl DrmCard {
    fn has_connected_display(&self) -> bool {
        !self.connected_connectors.is_empty()
    }
}

/// Result of checking the selected adapter against DRM display connectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterDecision {
    Allow,
    /// Selected adapter maps to a DRM card with no connected display output.
    FallbackNonDisplay,
}

/// Outcome of the runtime preflight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreflightOutcome {
    /// Proceed with Slint's WGPU30 adapter selection (env may have been
    /// sanitized, and the decision was logged).
    Continue,
    /// Selected adapter cannot present on this session; caller must exec the
    /// CPU/Skia fallback with this reason.
    FallbackCpu(String),
}

/// Mirrors wgpu 30's `initialize_adapter_from_env` matching rule exactly:
/// case-insensitive substring match over adapter names, first match wins.
/// Returns `None` instead of panicking when no adapter matches.
pub(crate) fn match_named_adapter<'a>(
    candidates: &'a [AdapterIdentity],
    requested: &str,
) -> Option<&'a AdapterIdentity> {
    let needle = requested.to_lowercase();
    candidates
        .iter()
        .find(|candidate| candidate.name.to_lowercase().contains(&needle))
}

fn normalize_pci_bus_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

fn canonical_pci_bus_id(id: &str) -> String {
    let normalized = normalize_pci_bus_id(id);
    let parts: Vec<&str> = normalized.split(':').collect();
    if parts.len() == 3 && parts[0].len() == 4 && parts[0].chars().all(|c| c.is_ascii_hexdigit()) {
        format!("{}:{}", parts[1], parts[2])
    } else {
        normalized
    }
}

/// Compares PCI bus identifiers, tolerating a missing PCI domain prefix
/// (`01:00.0` vs `0000:01:00.0`).
pub(crate) fn pci_bus_ids_match(a: &str, b: &str) -> bool {
    let a = canonical_pci_bus_id(a);
    let b = canonical_pci_bus_id(b);
    !a.is_empty() && !b.is_empty() && a == b
}

fn card_vendor_device_matches(card: &DrmCard, adapter: &AdapterIdentity) -> bool {
    card.vendor_id != 0
        && card.device_id != 0
        && card.vendor_id == (adapter.vendor & 0xffff)
        && card.device_id == (adapter.device & 0xffff)
}

/// DRM cards corresponding to an adapter. PCI bus id wins; vendor/device is a
/// fallback for drivers/Vulkan ICDs that do not expose `VK_EXT_pci_bus_info`.
fn matching_cards<'a>(adapter: &AdapterIdentity, cards: &'a [DrmCard]) -> Vec<&'a DrmCard> {
    if !adapter.pci_bus_id.trim().is_empty() {
        let by_pci: Vec<&DrmCard> = cards
            .iter()
            .filter(|card| pci_bus_ids_match(&adapter.pci_bus_id, &card.pci_bus_id))
            .collect();
        if !by_pci.is_empty() {
            return by_pci;
        }
    }
    cards
        .iter()
        .filter(|card| card_vendor_device_matches(card, adapter))
        .collect()
}

/// Pure selection policy:
/// - non-Wayland sessions (X11/XWayland/headless) are never restricted here;
/// - CPU/software adapters, unknown PCI identities, and hosts without DRM
///   sysfs are allowed so headless/CI/llvmpipe and multi-GPU X11 keep working;
/// - on Wayland a hardware adapter whose matching DRM card(s) have no
///   connected display connector is rejected in favor of CPU/Skia.
pub(crate) fn decide_adapter_selection(
    selected: Option<&AdapterIdentity>,
    cards: &[DrmCard],
    wayland: bool,
) -> AdapterDecision {
    if !wayland {
        return AdapterDecision::Allow;
    }
    let Some(selected) = selected else {
        return AdapterDecision::Allow;
    };
    if selected.is_cpu || cards.is_empty() {
        return AdapterDecision::Allow;
    }
    let matches = matching_cards(selected, cards);
    if matches.is_empty() {
        return AdapterDecision::Allow;
    }
    if matches.iter().all(|card| !card.has_connected_display()) {
        AdapterDecision::FallbackNonDisplay
    } else {
        AdapterDecision::Allow
    }
}

fn describe_display_binding(selected: &AdapterIdentity, cards: &[DrmCard]) -> String {
    let matches = matching_cards(selected, cards);
    if matches.is_empty() {
        return "no matching DRM card".to_string();
    }
    matches
        .iter()
        .map(|card| {
            if card.has_connected_display() {
                format!(
                    "{} connected=[{}]",
                    card.card,
                    card.connected_connectors.join(",")
                )
            } else {
                format!("{} connected=[]", card.card)
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn parse_hex_u32(value: &str) -> Option<u32> {
    let value = value.trim();
    let hex = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    u32::from_str_radix(hex, 16).ok()
}

fn parse_pci_id(value: &str) -> Option<(u32, u32)> {
    let (vendor, device) = value.trim().split_once(':')?;
    Some((parse_hex_u32(vendor)?, parse_hex_u32(device)?))
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

/// Reads `/sys/class/drm/card*` and their connector status plus PCI identity.
/// Returns an empty list when sysfs is unavailable; callers must treat that as
/// "unknown", not as "no display".
fn read_drm_cards_from(root: &Path) -> Vec<DrmCard> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();

    let card_names: Vec<String> = names
        .iter()
        .filter(|name| {
            name.strip_prefix("card").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit())
            })
        })
        .cloned()
        .collect();

    let mut cards = Vec::with_capacity(card_names.len());
    for card in card_names {
        let card_dir = root.join(&card);
        let connector_prefix = format!("{card}-");
        let mut connected_connectors = Vec::new();
        for name in &names {
            let Some(connector) = name.strip_prefix(&connector_prefix) else {
                continue;
            };
            let status = read_trimmed(&root.join(name).join("status"));
            if status.as_deref() == Some("connected") {
                connected_connectors.push(connector.to_string());
            }
        }

        let device_dir = card_dir.join("device");
        let uevent = std::fs::read_to_string(device_dir.join("uevent")).unwrap_or_default();
        let mut pci_bus_id = String::new();
        let mut vendor_id = 0u32;
        let mut device_id = 0u32;
        for line in uevent.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "PCI_SLOT_NAME" => pci_bus_id = normalize_pci_bus_id(value),
                "PCI_ID" => {
                    if let Some((vendor, device)) = parse_pci_id(value) {
                        vendor_id = vendor;
                        device_id = device;
                    }
                }
                _ => {}
            }
        }
        if vendor_id == 0 {
            vendor_id = read_trimmed(&device_dir.join("vendor"))
                .and_then(|value| parse_hex_u32(&value))
                .unwrap_or(0);
        }
        if device_id == 0 {
            device_id = read_trimmed(&device_dir.join("device"))
                .and_then(|value| parse_hex_u32(&value))
                .unwrap_or(0);
        }
        if pci_bus_id.is_empty() {
            if let Ok(resolved) = std::fs::canonicalize(&device_dir) {
                if let Some(name) = resolved.file_name().and_then(|name| name.to_str()) {
                    if name.contains(':') {
                        pci_bus_id = normalize_pci_bus_id(name);
                    }
                }
            }
        }

        cards.push(DrmCard {
            card,
            pci_bus_id,
            vendor_id,
            device_id,
            connected_connectors,
        });
    }
    cards
}

fn adapter_identity(info: &wgpu::AdapterInfo) -> AdapterIdentity {
    AdapterIdentity {
        name: info.name.clone(),
        vendor: info.vendor,
        device: info.device,
        pci_bus_id: normalize_pci_bus_id(&info.device_pci_bus_id),
        is_cpu: info.device_type == wgpu::DeviceType::Cpu,
    }
}

fn first_poll<F: Future>(future: F) -> Option<F::Output> {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

/// Replicates Slint's `default_backends_to_avoid` masking for the WGPU30
/// automatic configuration so the preflight instance sees the same adapters.
fn mask_backends(requested: wgpu::Backends) -> wgpu::Backends {
    let mut avoid = wgpu::Backends::GL;
    #[cfg(not(target_vendor = "apple"))]
    avoid.insert(wgpu::Backends::METAL);
    #[cfg(not(target_family = "windows"))]
    avoid.insert(wgpu::Backends::DX12);
    let masked = requested & !avoid;
    if masked.is_empty() {
        requested
    } else {
        masked
    }
}

/// Builds an instance descriptor equivalent to Slint's default automatic WGPU
/// configuration (`WGPUConfiguration::default()`).
fn slint_instance_descriptor() -> Result<(wgpu::InstanceDescriptor, wgpu::PowerPreference), String>
{
    match slint::wgpu_30::WGPUConfiguration::default() {
        slint::wgpu_30::WGPUConfiguration::Automatic(settings) => {
            let backends = mask_backends(settings.backends);
            Ok((
                wgpu::InstanceDescriptor {
                    backends,
                    flags: settings.instance_flags,
                    memory_budget_thresholds: settings.instance_memory_budget_thresholds,
                    backend_options: settings.backend_options,
                    display: None,
                },
                settings.power_preference,
            ))
        }
        _ => Err("default WGPUConfiguration is not Automatic".to_string()),
    }
}

fn predict_default_adapter(
    instance: &wgpu::Instance,
    power_preference: wgpu::PowerPreference,
) -> Option<AdapterIdentity> {
    let options = wgpu::RequestAdapterOptions {
        power_preference,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    };
    match first_poll(instance.request_adapter(&options)) {
        Some(Ok(adapter)) => Some(adapter_identity(&adapter.get_info())),
        Some(Err(error)) => {
            eprintln!(
                "[gpu] adapter preflight: 默认 adapter 探测失败（由后续初始化正常处理）: {error}"
            );
            None
        }
        None => {
            eprintln!("[gpu] adapter preflight: 默认 adapter 探测未同步返回，跳过显示 GPU 校验");
            None
        }
    }
}

fn preflight_runtime() -> Result<PreflightOutcome, String> {
    let (descriptor, power_preference) = slint_instance_descriptor()?;
    let instance = wgpu::Instance::new(descriptor);
    let adapters = first_poll(instance.enumerate_adapters(wgpu::Backends::all()))
        .ok_or_else(|| "enumerate_adapters did not complete synchronously".to_string())?;
    let candidates: Vec<AdapterIdentity> = adapters
        .iter()
        .map(|adapter| adapter_identity(&adapter.get_info()))
        .collect();
    let candidate_summary: Vec<String> = candidates
        .iter()
        .map(|candidate| {
            if candidate.pci_bus_id.is_empty() {
                candidate.name.clone()
            } else {
                format!("{}@{}", candidate.name, candidate.pci_bus_id)
            }
        })
        .collect();

    let requested = std::env::var("WGPU_ADAPTER_NAME").ok();
    let selected = match requested.as_deref() {
        Some(requested_name) => match match_named_adapter(&candidates, requested_name) {
            Some(found) => {
                eprintln!(
                    "[gpu] adapter preflight: WGPU_ADAPTER_NAME={requested_name:?} 匹配 adapter {:?} \
                     pci={:?} device_type={}",
                    found.name,
                    found.pci_bus_id,
                    if found.is_cpu { "cpu" } else { "hardware" }
                );
                Some(found.clone())
            }
            None => {
                // wgpu 30 panics inside initialize_adapter_from_env when
                // WGPU_ADAPTER_NAME has no match. Clear it and continue with
                // the normal default selection instead.
                eprintln!(
                    "[gpu] adapter preflight: WGPU_ADAPTER_NAME={requested_name:?} 未匹配任何可用 WGPU adapter \
                     （候选: {candidate_summary:?}）；忽略该变量并回退默认 adapter 选择 \
                     （避免 wgpu initialize_adapter_from_env panic）"
                );
                std::env::remove_var("WGPU_ADAPTER_NAME");
                predict_default_adapter(&instance, power_preference)
            }
        },
        None => predict_default_adapter(&instance, power_preference),
    };

    let wayland =
        crate::platform::SessionFacts::from_env().hint() == crate::platform::UiBackend::Wayland;
    if let Some(selected) = &selected {
        let cards = if wayland {
            read_drm_cards_from(Path::new("/sys/class/drm"))
        } else {
            Vec::new()
        };
        let decision = decide_adapter_selection(Some(selected), &cards, wayland);
        let display = if wayland {
            describe_display_binding(selected, &cards)
        } else {
            "not-wayland".to_string()
        };
        eprintln!(
            "[gpu] adapter preflight: selected={:?} vendor=0x{:04x} device=0x{:04x} pci={:?} \
             wayland={} display={} decision={:?}",
            selected.name,
            selected.vendor & 0xffff,
            selected.device & 0xffff,
            selected.pci_bus_id,
            wayland,
            display,
            decision
        );
        if decision == AdapterDecision::FallbackNonDisplay {
            return Ok(PreflightOutcome::FallbackCpu(format!(
                "选中的 WGPU adapter {:?}（PCI {}）在当前 Wayland 混合 GPU 环境中没有已连接的 DRM 显示输出 \
                 （{display}）；继续使用会在 dmabuf/queue-family surface 初始化阶段失败或 panic",
                selected.name, selected.pci_bus_id
            )));
        }
    } else {
        eprintln!(
            "[gpu] adapter preflight: 无可用 WGPU adapter（或默认选择未能同步预测）；\
             交由 BackendSelector/require_wgpu_30 正常报错并回退"
        );
    }
    Ok(PreflightOutcome::Continue)
}

/// Extracts a readable message from a caught panic payload.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Runs the adapter preflight for the default GPU path.
///
/// Never panics: a preflight failure logs and leaves the normal Slint/wgpu
/// path in charge. If the failure happened while `WGPU_ADAPTER_NAME` is set,
/// the variable is cleared defensively so wgpu's panicking lookup cannot run
/// on an unvalidated name.
pub(crate) fn preflight() -> PreflightOutcome {
    match std::panic::catch_unwind(preflight_runtime) {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => {
            eprintln!("[gpu] adapter preflight 未完成（{error}）；保持默认 WGPU 路径");
            if std::env::var_os("WGPU_ADAPTER_NAME").is_some() {
                std::env::remove_var("WGPU_ADAPTER_NAME");
                eprintln!(
                    "[gpu] adapter preflight 无法验证 WGPU_ADAPTER_NAME；已忽略该变量以规避 \
                     wgpu initialize_adapter_from_env panic"
                );
            }
            PreflightOutcome::Continue
        }
        Err(_) => {
            eprintln!("[gpu] adapter preflight 内部 panic；安全回退 CPU/Skia");
            PreflightOutcome::FallbackCpu("WGPU adapter preflight panicked".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(
        name: &str,
        vendor: u32,
        device: u32,
        pci_bus_id: &str,
        is_cpu: bool,
    ) -> AdapterIdentity {
        AdapterIdentity {
            name: name.to_string(),
            vendor,
            device,
            pci_bus_id: pci_bus_id.to_string(),
            is_cpu,
        }
    }

    fn card(name: &str, pci_bus_id: &str, vendor: u32, device: u32, connected: &[&str]) -> DrmCard {
        DrmCard {
            card: name.to_string(),
            pci_bus_id: pci_bus_id.to_string(),
            vendor_id: vendor,
            device_id: device,
            connected_connectors: connected.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn hybrid_cards() -> Vec<DrmCard> {
        vec![
            card("card1", "0000:17:00.0", 0x1002, 0x164e, &[]),
            card("card2", "0000:01:00.0", 0x10de, 0x2c02, &["DP-4"]),
        ]
    }

    #[test]
    fn named_adapter_match_is_case_insensitive_and_never_panics_on_miss() {
        let candidates = vec![
            adapter(
                "AMD Ryzen 9 7950X 16-Core Processor (RADV RAPHAEL_MENDOCINO)",
                0x1002,
                0x164e,
                "0000:17:00.0",
                false,
            ),
            adapter(
                "NVIDIA GeForce RTX 5080",
                0x10de,
                0x2c02,
                "0000:01:00.0",
                false,
            ),
        ];
        assert_eq!(
            match_named_adapter(&candidates, "raphael").map(|a| a.name.as_str()),
            Some("AMD Ryzen 9 7950X 16-Core Processor (RADV RAPHAEL_MENDOCINO)")
        );
        assert_eq!(
            match_named_adapter(&candidates, "rtx 5080").map(|a| a.name.as_str()),
            Some("NVIDIA GeForce RTX 5080")
        );
        assert!(match_named_adapter(&candidates, "NoSuchGpuXYZ").is_none());
        assert!(match_named_adapter(&[], "NVIDIA").is_none());
    }

    #[test]
    fn pci_bus_ids_match_with_or_without_domain() {
        assert!(pci_bus_ids_match("0000:01:00.0", "0000:01:00.0"));
        assert!(pci_bus_ids_match("0000:01:00.0", "01:00.0"));
        assert!(pci_bus_ids_match("01:00.0", "0000:01:00.0"));
        assert!(pci_bus_ids_match(" 0000:01:00.0 ", "0000:01:00.0"));
        assert!(!pci_bus_ids_match("0000:17:00.0", "0000:01:00.0"));
        assert!(!pci_bus_ids_match("", "0000:01:00.0"));
    }

    #[test]
    fn wayland_rejects_non_display_gpu_and_allows_display_gpu() {
        let cards = hybrid_cards();
        let raphael = adapter(
            "AMD Ryzen 9 7950X 16-Core Processor (RADV RAPHAEL_MENDOCINO)",
            0x1002,
            0x164e,
            "0000:17:00.0",
            false,
        );
        let nvidia = adapter(
            "NVIDIA GeForce RTX 5080",
            0x10de,
            0x2c02,
            "0000:01:00.0",
            false,
        );
        assert_eq!(
            decide_adapter_selection(Some(&raphael), &cards, true),
            AdapterDecision::FallbackNonDisplay
        );
        assert_eq!(
            decide_adapter_selection(Some(&nvidia), &cards, true),
            AdapterDecision::Allow
        );
        // X11/Wayland-off is not restricted: PRIME/offload keeps old behavior.
        assert_eq!(
            decide_adapter_selection(Some(&raphael), &cards, false),
            AdapterDecision::Allow
        );
    }

    #[test]
    fn vendor_device_fallback_identifies_non_display_gpu_without_pci_id() {
        let cards = hybrid_cards();
        let raphael_no_pci = adapter("Raphael", 0x1002, 0x164e, "", false);
        assert_eq!(
            decide_adapter_selection(Some(&raphael_no_pci), &cards, true),
            AdapterDecision::FallbackNonDisplay
        );
        let nvidia_no_pci = adapter("RTX 5080", 0x10de, 0x2c02, "", false);
        assert_eq!(
            decide_adapter_selection(Some(&nvidia_no_pci), &cards, true),
            AdapterDecision::Allow
        );
    }

    #[test]
    fn cpu_adapters_and_missing_drm_info_are_not_rejected() {
        let cards = hybrid_cards();
        let llvmpipe = adapter("llvmpipe (LLVM 20)", 0x10005, 0, "", true);
        assert_eq!(
            decide_adapter_selection(Some(&llvmpipe), &cards, true),
            AdapterDecision::Allow,
            "software adapter stays available for headless/explicit SLINT_WGPU_CPU"
        );
        let unknown = adapter("Unknown GPU", 0x1234, 0x5678, "0000:99:00.0", false);
        assert_eq!(
            decide_adapter_selection(Some(&unknown), &cards, true),
            AdapterDecision::Allow,
            "cannot prove non-display without a matching DRM card"
        );
        let nvidia = adapter("RTX 5080", 0x10de, 0x2c02, "0000:01:00.0", false);
        assert_eq!(
            decide_adapter_selection(Some(&nvidia), &[], true),
            AdapterDecision::Allow,
            "no DRM sysfs means unknown, not no-display"
        );
        assert_eq!(
            decide_adapter_selection(None, &cards, true),
            AdapterDecision::Allow
        );
    }

    #[test]
    fn parses_drm_cards_connectors_and_pci_identity() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for dir in [
            "card1/device",
            "card1-DP-1",
            "card1-Writeback-1",
            "card2/device",
            "card2-DP-4",
            "card2-DP-5",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("create fake sysfs dir");
        }
        std::fs::write(
            root.join("card1/device/uevent"),
            "DRIVER=amdgpu\nPCI_ID=1002:164E\nPCI_SLOT_NAME=0000:17:00.0\n",
        )
        .unwrap();
        std::fs::write(root.join("card1-DP-1/status"), "disconnected\n").unwrap();
        std::fs::write(root.join("card1-Writeback-1/status"), "unknown\n").unwrap();
        std::fs::write(
            root.join("card2/device/uevent"),
            "DRIVER=nvidia\nPCI_ID=10DE:2C02\nPCI_SLOT_NAME=0000:01:00.0\n",
        )
        .unwrap();
        std::fs::write(root.join("card2-DP-4/status"), "connected\n").unwrap();
        std::fs::write(root.join("card2-DP-5/status"), "disconnected\n").unwrap();

        let cards = read_drm_cards_from(root);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].card, "card1");
        assert_eq!(cards[0].pci_bus_id, "0000:17:00.0");
        assert_eq!((cards[0].vendor_id, cards[0].device_id), (0x1002, 0x164e));
        assert!(cards[0].connected_connectors.is_empty());
        assert_eq!(cards[1].card, "card2");
        assert_eq!(cards[1].pci_bus_id, "0000:01:00.0");
        assert_eq!((cards[1].vendor_id, cards[1].device_id), (0x10de, 0x2c02));
        assert_eq!(cards[1].connected_connectors, vec!["DP-4".to_string()]);

        // End-to-end pure decision on the parsed cards.
        let raphael = adapter("Raphael", 0x1002, 0x164e, "0000:17:00.0", false);
        let nvidia = adapter("RTX 5080", 0x10de, 0x2c02, "0000:01:00.0", false);
        assert_eq!(
            decide_adapter_selection(Some(&raphael), &cards, true),
            AdapterDecision::FallbackNonDisplay
        );
        assert_eq!(
            decide_adapter_selection(Some(&nvidia), &cards, true),
            AdapterDecision::Allow
        );
    }
}
