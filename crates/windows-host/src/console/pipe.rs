use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io,
    mem::size_of,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{IO::*, Pipes::*, Threading::*},
};
use zeroize::Zeroizing;

const MAX_PACKET: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);
// GENERIC_WRITE also grants FILE_CREATE_PIPE_INSTANCE for named pipes. A client
// needs read/write I/O and READ_CONTROL, but must never acquire the server right.
const CLIENT_ACCESS: u32 = (FILE_GENERIC_READ | FILE_GENERIC_WRITE) & !FILE_CREATE_PIPE_INSTANCE;
const SERVER_SECURITY: &str = "O:SYD:P(A;;GA;;;SY)(A;;0x0012019b;;;AU)";

pub(super) fn name(session: u32) -> String {
    format!(r"\\.\pipe\DeskStreamConsole-v1-{session}")
}

pub(super) struct Handle(pub HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Every pending operation is cancelled and joined before its buffer or OVERLAPPED is freed.
pub(super) struct Pipe(Handle);
impl Pipe {
    pub fn raw(&self) -> HANDLE {
        self.0.0
    }

    pub fn connect(name: &str) -> Result<Self> {
        let path = crate::wide(name);
        unsafe {
            let handle = CreateFileW(
                path.as_ptr(),
                CLIENT_ACCESS,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            );
            ensure!(
                handle != INVALID_HANDLE_VALUE,
                "内置 Windows 登录组件未就绪，请检查 DeskStream Host 服务 ({})",
                io::Error::last_os_error()
            );
            Ok(Self(Handle(handle)))
        }
    }

    pub fn server(session: u32) -> Result<Self> {
        Self::create(&name(session), SERVER_SECURITY)
    }

    pub fn enrollment_server(session: u32) -> Result<Self> {
        Self::create(&format!(r"\\.\pipe\DeskStreamEnrollment-v1-{session}"), SERVER_SECURITY)
    }

    fn create(name: &str, security: &str) -> Result<Self> {
        unsafe {
            let mut descriptor = ptr::null_mut();
            ensure!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    crate::wide(security).as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    ptr::null_mut()
                ) != 0,
                "console pipe ACL failed"
            );
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let handle = CreateNamedPipeW(
                crate::wide(name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                4096,
                0,
                &attributes,
            );
            let error = io::Error::last_os_error();
            LocalFree(descriptor);
            ensure!(
                handle != INVALID_HANDLE_VALUE,
                "console pipe creation failed: {error}"
            );
            Ok(Self(Handle(handle)))
        }
    }

    pub fn accept(&self, stop: &str) -> Result<bool> {
        let event = new_event()?;
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        if unsafe { ConnectNamedPipe(self.raw(), &mut overlapped) } != 0 {
            return Ok(true);
        }
        let error = unsafe { GetLastError() };
        if error == ERROR_PIPE_CONNECTED {
            return Ok(true);
        }
        ensure!(
            error == ERROR_IO_PENDING,
            "console pipe connection failed ({error})"
        );
        loop {
            if unsafe { WaitForSingleObject(event.0, 200) } == WAIT_OBJECT_0 {
                let mut count = 0;
                ensure!(
                    unsafe { GetOverlappedResult(self.raw(), &overlapped, &mut count, 0) } != 0,
                    "console pipe accept failed"
                );
                return Ok(true);
            }
            if crate::service_stop_requested(stop).unwrap_or(true) {
                cancel(self.raw(), &mut overlapped);
                return Ok(false);
            }
        }
    }

    pub fn disconnect(&self) {
        unsafe {
            DisconnectNamedPipe(self.raw());
        }
    }

    pub fn send(&self, value: &impl Serialize) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(value)?);
        ensure!(bytes.len() <= MAX_PACKET, "console message too large");
        let mut length = (bytes.len() as u32).to_le_bytes();
        self.transfer(&mut length, false)?;
        // WriteFile does not mutate its buffer; this copy keeps one bounded I/O implementation.
        let mut bytes = bytes;
        self.transfer(&mut bytes, false)
    }

    pub fn receive<T: DeserializeOwned>(&self) -> Result<T> {
        let mut length = [0u8; 4];
        self.transfer(&mut length, true)?;
        let length = u32::from_le_bytes(length) as usize;
        ensure!(
            (1..=MAX_PACKET).contains(&length),
            "invalid console message length"
        );
        let mut bytes = Zeroizing::new(vec![0; length]);
        self.transfer(&mut bytes, true)?;
        serde_json::from_slice(&bytes).context("invalid console message schema")
    }

    fn transfer(&self, bytes: &mut [u8], reading: bool) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        let mut offset = 0;
        while offset < bytes.len() {
            let event = new_event()?;
            let mut overlapped = OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            };
            let mut count = 0;
            let buffer = &mut bytes[offset..];
            let ok = unsafe {
                if reading {
                    ReadFile(
                        self.raw(),
                        buffer.as_mut_ptr(),
                        buffer.len() as u32,
                        &mut count,
                        &mut overlapped,
                    )
                } else {
                    WriteFile(
                        self.raw(),
                        buffer.as_ptr(),
                        buffer.len() as u32,
                        &mut count,
                        &mut overlapped,
                    )
                }
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                ensure!(
                    error.raw_os_error() == Some(ERROR_IO_PENDING as i32),
                    "console I/O failed: {error}"
                );
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(3000) as u32;
                if unsafe { WaitForSingleObject(event.0, remaining) } != WAIT_OBJECT_0 {
                    cancel(self.raw(), &mut overlapped);
                    anyhow::bail!("Windows 登录组件响应超时");
                }
                ensure!(
                    unsafe { GetOverlappedResult(self.raw(), &overlapped, &mut count, 0) } != 0,
                    "console I/O ended: {}",
                    io::Error::last_os_error()
                );
            }
            ensure!(count > 0, "Windows 登录组件已断开");
            offset += count as usize;
        }
        Ok(())
    }
}

/// Read ownership from the connected kernel object, not from data sent by a peer.
/// The server explicitly assigns SYSTEM ownership; no client receives WRITE_OWNER.
pub(super) fn system_owned(pipe: HANDLE) -> Result<bool> {
    let mut owner = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let result = unsafe {
        GetSecurityInfo(pipe, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &mut owner,
            ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut descriptor)
    };
    ensure!(result == ERROR_SUCCESS, "cannot verify console pipe owner ({result})");
    let system = !owner.is_null() && unsafe { IsWellKnownSid(owner, WinLocalSystemSid) } != 0;
    unsafe { LocalFree(descriptor); }
    Ok(system)
}

fn new_event() -> Result<Handle> {
    let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    ensure!(!handle.is_null(), "console I/O event failed");
    Ok(Handle(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_user_pipe_does_not_authenticate_as_system() -> Result<()> {
        let name = format!(r"\\.\pipe\DeskStreamOwnerTest-{}", uuid::Uuid::new_v4());
        let server = Pipe::create(&name, "D:P(A;;GA;;;SY)(A;;0x0012019b;;;AU)")?;
        let client = Pipe::connect(&name)?;
        assert!(!system_owned(client.raw())?, "ordinary pipe must not pass SYSTEM authentication");
        drop(client);
        drop(server);
        Ok(())
    }
}

fn cancel(pipe: HANDLE, operation: &mut OVERLAPPED) {
    unsafe {
        CancelIoEx(pipe, operation);
        let mut count = 0;
        GetOverlappedResult(pipe, operation, &mut count, 1);
    }
}
