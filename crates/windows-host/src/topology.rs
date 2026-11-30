//! Serialize the meaningful CCD fields, including cloned source relationships and target timings.
//! Device interface names identify outputs across restarts; adapter LUIDs are only valid for one boot.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, mem::size_of, ptr};
use windows_sys::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, LUID, POINTL},
};

use crate::read_wide;

pub(crate) struct Config {
    pub paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    pub modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Config {
    pub fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Self> {
        for _ in 0..4 {
            let (mut p, mut m) = (0, 0);
            let rc = unsafe { GetDisplayConfigBufferSizes(flags, &mut p, &mut m) };
            ensure!(rc == 0, "GetDisplayConfigBufferSizes returned {rc}");
            ensure!(
                p <= 4096 && m <= 8192,
                "oversized Windows display configuration"
            );
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); p as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
            let rc = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut p,
                    paths.as_mut_ptr(),
                    &mut m,
                    modes.as_mut_ptr(),
                    ptr::null_mut(),
                )
            };
            if rc == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            ensure!(rc == 0, "QueryDisplayConfig returned {rc}");
            paths.truncate(p as usize);
            modes.truncate(m as usize);
            return Ok(Self { paths, modes });
        }
        bail!("Windows display topology is changing")
    }

    pub fn active() -> Result<Self> {
        Self::query(QDC_ONLY_ACTIVE_PATHS)
    }

    fn set(&self, phase: SET_DISPLAY_CONFIG_FLAGS) -> Result<()> {
        ensure!(!self.paths.is_empty(), "refusing empty display topology");
        let rc = unsafe {
            SetDisplayConfig(
                self.paths.len() as u32,
                self.paths.as_ptr(),
                self.modes.len() as u32,
                if self.modes.is_empty() {
                    ptr::null()
                } else {
                    self.modes.as_ptr()
                },
                SDC_USE_SUPPLIED_DISPLAY_CONFIG
                    | phase
                    | if self.modes.is_empty() {
                        SDC_ALLOW_CHANGES
                    } else {
                        0
                    },
            )
        };
        ensure!(rc == 0, "SetDisplayConfig({phase}) returned {rc}");
        Ok(())
    }
}

fn header<T>(kind: i32, adapter_id: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size_of::<T>() as u32,
        adapterId: adapter_id,
        id,
    }
}

pub fn source_name(path: &DISPLAYCONFIG_PATH_INFO) -> Result<String> {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            path.sourceInfo.adapterId,
            path.sourceInfo.id,
        ),
        ..Default::default()
    };
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    ensure!(rc == 0, "display source lookup returned {rc}");
    Ok(read_wide(&info.viewGdiDeviceName))
}

pub fn target_name(path: &DISPLAYCONFIG_PATH_INFO) -> Result<(String, String)> {
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            path.targetInfo.adapterId,
            path.targetInfo.id,
        ),
        ..Default::default()
    };
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    ensure!(rc == 0, "display target lookup returned {rc}");
    Ok((
        read_wide(&info.monitorDevicePath),
        read_wide(&info.monitorFriendlyDeviceName),
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(Default))]
struct Source {
    width: u32,
    height: u32,
    format: i32,
    position: [i32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(Default))]
struct Signal {
    pixel_rate: u64,
    hsync: [u32; 2],
    vsync: [u32; 2],
    active: [u32; 2],
    total: [u32; 2],
    video_standard: u32,
    scan: i32,
}

fn fraction(r: DISPLAYCONFIG_RATIONAL) -> [u32; 2] {
    [r.Numerator, r.Denominator]
}
fn rational(r: [u32; 2]) -> DISPLAYCONFIG_RATIONAL {
    DISPLAYCONFIG_RATIONAL {
        Numerator: r[0],
        Denominator: r[1],
    }
}
fn region(r: [u32; 2]) -> DISPLAYCONFIG_2DREGION {
    DISPLAYCONFIG_2DREGION { cx: r[0], cy: r[1] }
}

impl From<DISPLAYCONFIG_VIDEO_SIGNAL_INFO> for Signal {
    fn from(info: DISPLAYCONFIG_VIDEO_SIGNAL_INFO) -> Self {
        Self {
            pixel_rate: info.pixelRate,
            hsync: fraction(info.hSyncFreq),
            vsync: fraction(info.vSyncFreq),
            active: [info.activeSize.cx, info.activeSize.cy],
            total: [info.totalSize.cx, info.totalSize.cy],
            video_standard: unsafe { info.Anonymous.videoStandard },
            scan: info.scanLineOrdering,
        }
    }
}

impl From<&Signal> for DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
    fn from(info: &Signal) -> Self {
        Self {
            pixelRate: info.pixel_rate,
            hSyncFreq: rational(info.hsync),
            vSyncFreq: rational(info.vsync),
            activeSize: region(info.active),
            totalSize: region(info.total),
            Anonymous: DISPLAYCONFIG_VIDEO_SIGNAL_INFO_0 {
                videoStandard: info.video_standard,
            },
            scanLineOrdering: info.scan,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Route {
    pub source_name: String,
    source_id: u32,
    pub target_path: String,
    pub virtual_display: bool,
    rotation: i32,
    scaling: i32,
    refresh: [u32; 2],
    scan: i32,
    source: Source,
    signal: Signal,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Snapshot(pub Vec<Route>);

fn available_paths() -> Result<Vec<(String, DISPLAYCONFIG_PATH_INFO)>> {
    let mut available = Vec::new();
    for path in Config::query(QDC_ALL_PATHS)?.paths {
        if path.targetInfo.targetAvailable != 0
            && let Ok((id, _)) = target_name(&path)
            && !id.is_empty()
        {
            available.push((id, path));
        }
    }
    Ok(available)
}

pub(crate) fn virtual_output(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    path.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
        || crate::driver::bundled_adapter(path.targetInfo.adapterId)
}

/// Read-only test used to avoid adding a second vendor monitor during installer repair.
pub fn has_builtin_display_target() -> Result<bool> {
    Ok(available_paths()?.iter().any(|(_, path)| crate::driver::bundled_adapter(path.targetInfo.adapterId)))
}

fn physical(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    !virtual_output(path) && !matches!(
        path.targetInfo.outputTechnology,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER
    )
}

fn use_windows_layout(require_lock: bool) -> Result<()> {
    for phase in [SDC_VALIDATE, SDC_APPLY] {
        if phase == SDC_APPLY && require_lock {
            crate::session::lock_confirmed()?;
        }
        let status = unsafe {
            SetDisplayConfig(
                0,
                ptr::null(),
                0,
                ptr::null(),
                SDC_USE_DATABASE_CURRENT | phase,
            )
        };
        ensure!(status == 0, "Windows persisted topology returned {status}");
    }
    Ok(())
}
impl Snapshot {
    pub fn capture(config: &Config) -> Result<Self> {
        let mut routes = Vec::new();
        for path in &config.paths {
            let source_mode = config
                .modes
                .get(unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize)
                .context("missing source mode")?;
            let target_mode = config
                .modes
                .get(unsafe { path.targetInfo.Anonymous.modeInfoIdx } as usize)
                .context("missing target timing")?;
            ensure!(
                source_mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && target_mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                "unexpected display mode type"
            );
            let s = unsafe { source_mode.Anonymous.sourceMode };
            let signal = unsafe { target_mode.Anonymous.targetMode.targetVideoSignalInfo };
            let (target_path, _) = target_name(path)?;
            ensure!(
                !target_path.is_empty(),
                "Windows did not supply a stable target identity; refusing topology change"
            );
            routes.push(Route {
                source_name: source_name(path)?,
                source_id: path.sourceInfo.id,
                target_path,
                virtual_display: virtual_output(path),
                rotation: path.targetInfo.rotation,
                scaling: path.targetInfo.scaling,
                refresh: fraction(path.targetInfo.refreshRate),
                scan: path.targetInfo.scanLineOrdering,
                source: Source {
                    width: s.width,
                    height: s.height,
                    format: s.pixelFormat,
                    position: [s.position.x, s.position.y],
                },
                signal: signal.into(),
            });
        }
        ensure!(!routes.is_empty(), "no active displays");
        Ok(Self(routes))
    }

    pub fn private_route(&self, id: &str) -> Result<Self> {
        let mut route = self
            .independent_virtual_output(id)
            .context("select an independent active indirect virtual Windows display")?
            .clone();
        route.source.position = [0, 0];
        Ok(Self(vec![route]))
    }

    fn independent_virtual_output(&self, id: &str) -> Option<&Route> {
        // A capture source with multiple active target paths is a clone, including physical mirrors.
        let mut outputs = self
            .0
            .iter()
            .filter(|r| r.source_name.eq_ignore_ascii_case(id));
        let first = outputs.next()?;
        (first.virtual_display && outputs.next().is_none()).then_some(first)
    }

    fn privacy_availability(&self, signer: impl Fn(usize) -> Result<String>) -> (bool, String) {
        let mut eligible = false;
        let mut lines = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (i, route) in self.0.iter().enumerate() {
            if !route.virtual_display || !seen.insert(route.source_name.to_ascii_lowercase()) {
                continue;
            }
            let id = &route.source_name;
            if self.independent_virtual_output(id).is_none() {
                lines.push(format!(
                    "{id} 正在复制到多个输出；请在 Windows 显示设置中选用“扩展这些显示器”。"
                ));
                continue;
            }
            match signer(i) {
                Ok(name) => {
                    eligible = true;
                    lines.push(format!(
                        "{id}（{} × {}）可用于防窥，驱动目录签名者为 {name}。",
                        route.source.width, route.source.height,
                    ));
                }
                Err(e) => lines.push(format!("{id} 的驱动目录签名未通过验证（{e:#}）。")),
            }
        }
        if lines.is_empty() {
            lines.push("未检测到独立的防窥输出。请用 DeskStream 完整安装包修复，并检查 Windows 显示设置中的扩展屏。".into());
        }
        (eligible, lines.join("\n"))
    }

    /// Rebuild indices with the current adapter LUIDs. Fail before applying if an output disappeared.
    pub fn restore(&self) -> Result<()> {
        self.restore_checked(false)
    }

    pub fn restore_checked(&self, require_lock: bool) -> Result<()> {
        let config = self.rebuild()?;
        config.set(SDC_VALIDATE)?;
        if require_lock {
            crate::session::lock_confirmed()?;
        }
        config.set(SDC_APPLY)?;
        let applied = Self::capture(&Config::active()?)?;
        ensure!(
            self.matches_layout(&applied),
            "Windows did not restore the requested display layout"
        );
        Ok(())
    }

    /// If hardware was unplugged, apply the same lock policy to every fallback layout.
    /// Archive the original topology separately once local access is restored.
    pub fn recover(&self, require_lock: bool) -> Result<Option<String>> {
        let failure = match self.restore_checked(require_lock) {
            Ok(()) => return Ok(None),
            Err(e) => e,
        };
        let available = available_paths()?;
        let present = |r: &Route| {
            available.iter().any(|(id, p)| {
                id.eq_ignore_ascii_case(&r.target_path) && p.sourceInfo.id == r.source_id
            })
        };
        let missing: Vec<_> = self
            .0
            .iter()
            .filter(|r| !present(r))
            .map(|r| r.source_name.as_str())
            .collect();
        if missing.is_empty() {
            return Err(failure);
        }
        let note = format!(
            "原显示路径已断开（{}），已按当前连接的设备恢复显示。",
            missing.join("、")
        );
        if let Some(surviving) = self.surviving_layout(present)
            && surviving.restore_checked(require_lock).is_ok()
        {
            return Ok(Some(note));
        }
        let connected_physical: Vec<_> = available.iter().filter(|(_, p)| physical(p)).collect();
        if use_windows_layout(require_lock).is_ok() {
            let active = Config::active()?;
            if !active.paths.is_empty()
                && (connected_physical.is_empty() || active.paths.iter().any(physical))
            {
                return Ok(Some(note));
            }
        }
        // If the database only activates a virtual target, let Windows choose a valid default mode
        // for one actual connected monitor. Try another route if a GPU rejects this source/target pair.
        for (id, template) in connected_physical {
            let mut p = *template;
            p.flags = windows_sys::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE;
            p.sourceInfo.Anonymous.modeInfoIdx = u32::MAX;
            p.targetInfo.Anonymous.modeInfoIdx = u32::MAX;
            p.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
            p.targetInfo.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
            p.targetInfo.refreshRate = Default::default();
            p.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
            let single = Config {
                paths: vec![p],
                modes: Vec::new(),
            };
            if single.set(SDC_VALIDATE).is_err() {
                continue;
            }
            if require_lock {
                crate::session::lock_confirmed()?;
            }
            if single.set(SDC_APPLY).is_ok()
                && Config::active()?.paths.iter().any(|p| {
                    physical(p)
                        && target_name(p).is_ok_and(|(name, _)| name.eq_ignore_ascii_case(id))
                })
            {
                return Ok(Some(note));
            }
        }
        Err(failure.context("Windows could not reopen an available physical display"))
    }
    fn surviving_layout(&self, present: impl Fn(&Route) -> bool) -> Option<Self> {
        let mut routes: Vec<_> = self.0.iter().filter(|r| present(r)).cloned().collect();
        let anchor = routes
            .iter()
            .find(|r| !r.virtual_display && r.source.position == [0, 0])
            .or_else(|| routes.iter().find(|r| !r.virtual_display))?;
        let [x, y] = anchor.source.position;
        for route in &mut routes {
            route.source.position = [
                route.source.position[0].saturating_sub(x),
                route.source.position[1].saturating_sub(y),
            ];
        }
        Some(Self(routes))
    }
    fn matches_layout(&self, actual: &Self) -> bool {
        self.0.len() == actual.0.len()
            && self.0.iter().all(|want| {
                actual.0.iter().any(|have| {
                    let same_refresh = u64::from(want.refresh[0]) * u64::from(have.refresh[1])
                        == u64::from(have.refresh[0]) * u64::from(want.refresh[1]);
                    want.target_path.eq_ignore_ascii_case(&have.target_path)
                        && want.source_id == have.source_id
                        && want.rotation == have.rotation
                        && want.source == have.source
                        && want.scaling == have.scaling
                        && want.signal.active == have.signal.active
                        && same_refresh
                })
            })
    }

    fn rebuild(&self) -> Result<Config> {
        let named = available_paths()?;
        let mut sources = HashMap::new();
        let mut config = Config {
            paths: Vec::new(),
            modes: Vec::new(),
        };
        for route in &self.0 {
            let mut path = named
                .iter()
                .find(|(id, p)| {
                    id.eq_ignore_ascii_case(&route.target_path)
                        && p.sourceInfo.id == route.source_id
                })
                .map(|(_, p)| *p)
                .with_context(|| {
                    format!("saved display path is unavailable: {}", route.source_name)
                })?;
            // Omit transient path status flags. Use the legacy mode indices queried without virtual-mode awareness.
            path.flags = windows_sys::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE;
            path.targetInfo.rotation = route.rotation;
            path.targetInfo.scaling = route.scaling;
            path.targetInfo.refreshRate = rational(route.refresh);
            path.targetInfo.scanLineOrdering = route.scan;
            let adapter = path.sourceInfo.adapterId;
            let source_index = sources
                .entry((adapter.HighPart, adapter.LowPart, path.sourceInfo.id))
                .or_insert_with(|| {
                    let index = config.modes.len() as u32;
                    config.modes.push(DISPLAYCONFIG_MODE_INFO {
                        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                        id: path.sourceInfo.id,
                        adapterId: adapter,
                        Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                            sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                                width: route.source.width,
                                height: route.source.height,
                                pixelFormat: route.source.format,
                                position: POINTL {
                                    x: route.source.position[0],
                                    y: route.source.position[1],
                                },
                            },
                        },
                    });
                    index
                });
            path.sourceInfo.Anonymous.modeInfoIdx = *source_index;
            path.targetInfo.Anonymous.modeInfoIdx = config.modes.len() as u32;
            config.modes.push(DISPLAYCONFIG_MODE_INFO {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                id: path.targetInfo.id,
                adapterId: path.targetInfo.adapterId,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    targetMode: DISPLAYCONFIG_TARGET_MODE {
                        targetVideoSignalInfo: (&route.signal).into(),
                    },
                },
            });
            config.paths.push(path);
        }
        Ok(config)
    }
}

fn privacy_diagnostic() -> Result<(bool, String)> {
    let active = Config::active().context("无法读取 Windows 当前显示路径")?;
    if active.paths.is_empty() {
        return Ok((false, "Windows 当前没有启用的显示输出。".into()));
    }
    let snapshot = Snapshot::capture(&active).context("无法读取当前显示配置的恢复信息")?;
    Ok(snapshot.privacy_availability(|i| {
        crate::driver::verified_signer(active.paths[i].targetInfo.adapterId)
    }))
}

/// Read active CCD paths and their installed driver catalog signatures without changing any display.
pub fn privacy_display_report() -> Result<String> {
    Ok(privacy_diagnostic()?.1)
}

/// Return whether an independent active virtual output has a verified installed driver signature.
pub fn has_privacy_display() -> Result<bool> {
    Ok(privacy_diagnostic()?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_report_requires_a_unique_virtual_path_and_its_own_verified_driver() {
        let route = |id: &str, virtual_display| Route {
            source_name: id.into(),
            virtual_display,
            ..Default::default()
        };
        let topology = Snapshot(vec![
            route("Mixed", true),
            route("mixed", false),
            route("Physical", false),
            route("Clone", true),
            route("CLONE", true),
            route("Unsigned", true),
            route("Verified", true),
        ]);
        let (ready, report) = topology.privacy_availability(|idx| match idx {
            5 => bail!("fixture validation failure"),
            6 => Ok("test publisher".into()),
            _ => panic!("only independent virtual drivers may be verified"),
        });
        assert!(ready);
        assert!(report.contains("Mixed 正在复制") && report.contains("Clone 正在复制"));
        assert!(report.contains("Unsigned 的驱动目录签名未通过验证"));
        assert!(report.contains("test publisher") && report.contains("Verified"));
        assert!(!report.contains("Physical"));
        assert!(
            topology.private_route("Mixed").is_err() && topology.private_route("Clone").is_err()
        );
        assert!(topology.private_route("Verified").is_ok());
        assert!(!topology.privacy_availability(|_| bail!("unverified")).0);
        let (available, message) = Snapshot(vec![route("physical", false)])
            .privacy_availability(|_| panic!("physical display is ineligible"));
        assert!(!available && message.contains("未检测到"));
    }
    #[test]
    fn missing_primary_rebases_surviving_layout_without_claiming_virtual_recovery() {
        let make = |id: &str, x, virtual_display| Route {
            target_path: id.into(),
            virtual_display,
            source: Source {
                position: [x, 0],
                ..Default::default()
            },
            ..Default::default()
        };
        let saved = Snapshot(vec![
            make("gone", 0, false),
            make("side", -1920, false),
            make("virtual", -3840, true),
        ]);
        let repaired = saved.surviving_layout(|r| r.target_path != "gone").unwrap();
        assert_eq!(repaired.0.len(), 2);
        assert_eq!(repaired.0[0].source.position, [0, 0]);
        assert_eq!(repaired.0[1].source.position, [-1920, 0]);
        assert!(saved.surviving_layout(|r| r.virtual_display).is_none());
    }
    #[test]
    #[ignore = "requires a Windows interactive console; queries topology and invokes validation only"]
    fn read_only_display_probe() {
        println!("desktop={:?}", crate::desktop_state());
        let monitors = crate::monitors().unwrap();
        for monitor in monitors {
            println!(
                "{} {}x{} primary={} virtual={} modes={}",
                monitor.id,
                monitor.width,
                monitor.height,
                monitor.primary,
                monitor.virtual_display,
                crate::modes(&monitor.id).unwrap().len()
            );
        }
        let active = Config::active().unwrap();
        for path in &active.paths {
            println!(
                "adapter catalog verification: {:?}",
                crate::driver::verified_signer(path.targetInfo.adapterId)
            );
        }
        let snapshot = Snapshot::capture(&active).unwrap();
        let encoded = serde_json::to_vec(&snapshot).unwrap();
        let decoded: Snapshot = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(snapshot, decoded);
        assert!(snapshot.matches_layout(&decoded));
        decoded.rebuild().unwrap().set(SDC_VALIDATE).unwrap();
        println!(
            "{} active targets; original topology passed Windows SDC_VALIDATE",
            decoded.0.len()
        );
    }
}
