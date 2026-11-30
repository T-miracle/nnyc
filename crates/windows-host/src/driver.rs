//! Validate the installed INF catalog for the adapter actually driving the private output.
use anyhow::{Context, Result, ensure};
use std::{io, mem::size_of, ptr};
use windows_sys::Win32::{
    Devices::{DeviceAndDriverInstallation::*, Display::*, Properties::*},
    Foundation::{ERROR_INSUFFICIENT_BUFFER, LUID},
};

fn success(rc: i32, operation: &str) -> Result<()> {
    if rc == 0 {
        return Err(io::Error::last_os_error()).context(operation.to_owned());
    }
    Ok(())
}

struct DeviceList(HDEVINFO);
impl Drop for DeviceList {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn adapter_device(luid: LUID) -> Result<(DeviceList, SP_DEVINFO_DATA)> {
    unsafe {
        let mut adapter = DISPLAYCONFIG_ADAPTER_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
                size: size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
                adapterId: luid,
                id: 0,
            },
            ..Default::default()
        };
        let rc = DisplayConfigGetDeviceInfo(&mut adapter.header);
        ensure!(rc == 0, "cannot identify selected display adapter ({rc})");
        let set = DeviceList(SetupDiCreateDeviceInfoList(ptr::null(), ptr::null_mut()));
        ensure!(
            set.0 != -1,
            "cannot open display device list: {}",
            io::Error::last_os_error()
        );
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        success(
            SetupDiOpenDeviceInterfaceW(
                set.0,
                adapter.adapterDevicePath.as_ptr(),
                0,
                &mut interface,
            ),
            "open adapter interface",
        )?;
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut bytes = 0;
        // With a null detail buffer, SetupAPI still returns the associated device data.
        let sized = SetupDiGetDeviceInterfaceDetailW(
            set.0,
            &interface,
            ptr::null_mut(),
            0,
            &mut bytes,
            &mut device,
        );
        ensure!(
            sized != 0
                || io::Error::last_os_error().raw_os_error()
                    == Some(ERROR_INSUFFICIENT_BUFFER as i32),
            "cannot resolve interface device instance"
        );
        Ok((set, device))
    }
}

/// Windows may advertise the bundled indirect adapter's connector as wired.
/// The exact PnP hardware ID identifies the adapter independently of monitor labels.
pub(crate) fn bundled_adapter(luid: LUID) -> bool {
    use std::{collections::HashMap, sync::{Mutex, OnceLock}};
    // An adapter LUID is stable for its lifetime in this boot. Keep per-input privacy
    // checks on live target paths without repeating SetupAPI discovery for each event.
    static KNOWN: OnceLock<Mutex<HashMap<(i32, u32), bool>>> = OnceLock::new();
    let cache = KNOWN.get_or_init(Default::default);
    let id = (luid.HighPart, luid.LowPart);
    if let Ok(found) = cache.lock() && let Some(&vendor) = found.get(&id) { return vendor; }
    let Ok((set, device)) = adapter_device(luid) else { return false; };
    let Ok(vendor) = is_bundled_device(&set, &device) else { return false; };
    if let Ok(mut known) = cache.lock() { known.insert(id, vendor); }
    vendor
}

fn is_bundled_device(set: &DeviceList, device: &SP_DEVINFO_DATA) -> Result<bool> {
    let mut ids = [0u16; 512];
    let (mut ty, mut bytes) = (0, 0);
    let ok = unsafe { SetupDiGetDevicePropertyW(set.0, device, &DEVPKEY_Device_HardwareIds,
        &mut ty, ids.as_mut_ptr().cast(), size_of_val(&ids) as u32, &mut bytes, 0) };
    ensure!(ok != 0 && ty == DEVPROP_TYPE_STRING_LIST && bytes as usize <= size_of_val(&ids),
        "cannot verify adapter hardware identifiers");
    Ok(ids[..bytes as usize / 2].split(|&ch| ch == 0)
        .any(|hwid| String::from_utf16_lossy(hwid).eq_ignore_ascii_case("usbmmIdd")))
}

/// Remove only the adapter recorded by the full installer; Windows enforces administrator access.
pub fn remove_builtin_display() -> Result<bool> {
    let key = windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\DeskStream\PrivacyDisplay")?;
    let instance = key.get_string("DeviceInstance")?;
    ensure!(instance.starts_with("ROOT\\") && !instance.contains('\0'), "invalid privacy display registration");
    unsafe {
        let set = DeviceList(SetupDiCreateDeviceInfoList(ptr::null(), ptr::null_mut()));
        ensure!(set.0 != -1, "cannot open device list");
        let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        success(SetupDiOpenDeviceInfoW(set.0, crate::wide(&instance).as_ptr(), ptr::null_mut(), 0, &mut device),
            "open registered privacy adapter")?;
        ensure!(is_bundled_device(&set, &device)?, "registered adapter hardware ID changed");
        let mut reboot = 0;
        success(DiUninstallDevice(ptr::null_mut(), set.0, &device, 0, &mut reboot), "remove registered privacy adapter")?;
        Ok(reboot != 0)
    }
}

pub(crate) fn verified_signer(luid: LUID) -> Result<String> {
    let (set, device) = adapter_device(luid)?;
    unsafe {
        let (mut bytes, mut inf) = (0, [0u16; 512]);
        let mut property_type = 0;
        success(
            SetupDiGetDevicePropertyW(
                set.0,
                &device,
                &DEVPKEY_Device_DriverInfPath,
                &mut property_type,
                inf.as_mut_ptr().cast(),
                size_of_val(&inf) as u32,
                &mut bytes,
                0,
            ),
            "read installed display driver INF",
        )?;
        ensure!(
            property_type == DEVPROP_TYPE_STRING,
            "invalid installed INF property"
        );
        let mut path = vec![0u16; 32_768];
        success(
            SetupGetInfDriverStoreLocationW(
                inf.as_ptr(),
                ptr::null(),
                ptr::null(),
                path.as_mut_ptr(),
                path.len() as u32,
                &mut bytes,
            ),
            "resolve installed INF in driver store",
        )?;
        let mut signer = SP_INF_SIGNER_INFO_V2_W {
            cbSize: size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32,
            ..Default::default()
        };
        success(
            SetupVerifyInfFileW(path.as_ptr(), ptr::null(), &mut signer),
            "verify display driver catalog signature",
        )?;
        let name = crate::read_wide(&signer.DigitalSigner);
        ensure!(
            !name.is_empty(),
            "display driver has no identifiable catalog signer"
        );
        Ok(name)
    }
}
