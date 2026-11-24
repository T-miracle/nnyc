use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, mem::size_of, ptr};
use windows_sys::Win32::{
    Devices::Display::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL, Graphics::Gdi::*,
};

use crate::{
    topology::{Config, source_name, target_name},
    wide,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Monitor {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub virtual_display: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

fn devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    }
}

fn current(id: &str) -> Result<DEVMODEW> {
    let mut dm = devmode();
    ensure!(
        unsafe { EnumDisplaySettingsW(wide(id).as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0,
        "monitor is unavailable: {id}"
    );
    Ok(dm)
}

/// Return GDI capture sources. A source mirrored onto a physical target is never marked private.
pub fn monitors() -> Result<Vec<Monitor>> {
    let config = Config::active()?;
    let mut result: Vec<Monitor> = Vec::new();
    for path in &config.paths {
        let id = source_name(path)?;
        let virtual_display =
            path.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL;
        if let Some(existing) = result.iter_mut().find(|m| m.id == id) {
            existing.virtual_display &= virtual_display;
            continue;
        }
        let dm = current(&id)?;
        let position = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        let name = target_name(path)
            .ok()
            .map(|(_, s)| s)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        result.push(Monitor {
            id,
            name,
            x: position.x,
            y: position.y,
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            primary: position.x == 0 && position.y == 0,
            virtual_display,
        });
    }
    Ok(result)
}

pub fn modes(id: &str) -> Result<Vec<Mode>> {
    let active = current(id)?;
    let id = wide(id);
    let mut distinct = BTreeSet::new();
    for i in 0.. {
        let mut dm = devmode();
        if unsafe { EnumDisplaySettingsW(id.as_ptr(), i, &mut dm) } == 0 {
            break;
        }
        if dm.dmBitsPerPel == active.dmBitsPerPel && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0 {
            distinct.insert(Mode {
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                hz: dm.dmDisplayFrequency,
            });
        }
    }
    Ok(distinct.into_iter().collect())
}

pub(crate) fn change_mode(id: &str, desired: Mode) -> Result<()> {
    ensure!(
        modes(id)?.contains(&desired),
        "Windows does not list this display mode"
    );
    let mut dm = current(id)?;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    dm.dmPelsWidth = desired.width;
    dm.dmPelsHeight = desired.height;
    dm.dmDisplayFrequency = desired.hz;
    for flags in [CDS_TEST, 0] {
        let rc = unsafe {
            ChangeDisplaySettingsExW(wide(id).as_ptr(), &dm, ptr::null_mut(), flags, ptr::null())
        };
        ensure!(
            rc == DISP_CHANGE_SUCCESSFUL,
            "ChangeDisplaySettingsEx returned {rc}"
        );
    }
    let effective = current(id)?;
    ensure!(
        (
            effective.dmPelsWidth,
            effective.dmPelsHeight,
            effective.dmDisplayFrequency
        ) == (desired.width, desired.height, desired.hz),
        "Windows applied a different display mode"
    );
    Ok(())
}
