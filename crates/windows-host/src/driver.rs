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

pub(crate) fn verified_signer(luid: LUID) -> Result<String> {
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
        let mut inf = [0u16; 512];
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
