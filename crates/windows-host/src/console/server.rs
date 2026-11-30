use super::{
    Request, Response,
    capture::Capture,
    pipe::{Handle, Pipe},
};
use anyhow::{Context, Result, ensure};
use std::{mem::size_of, path::PathBuf, ptr};
use windows_sys::Win32::{
    Foundation::*,
    Security::*,
    System::{Pipes::*, RemoteDesktop::*, Threading::*},
};

pub(super) fn current_session() -> Result<u32> {
    let mut session = 0;
    ensure!(
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } != 0
            && session != 0
            && session == unsafe { WTSGetActiveConsoleSessionId() },
        "Windows 控制台会话已切换"
    );
    Ok(session)
}

fn process_token(process: HANDLE) -> Result<Handle> {
    let mut token = ptr::null_mut();
    ensure!(
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } != 0,
        "cannot verify console peer token: {}",
        std::io::Error::last_os_error()
    );
    Ok(Handle(token))
}

fn user(token: HANDLE) -> Result<Vec<usize>> {
    let mut size = 0;
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut size);
    }
    ensure!(
        (size_of::<TOKEN_USER>() as u32..=4096).contains(&size),
        "invalid console peer SID"
    );
    let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    ensure!(
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        } != 0,
        "cannot verify console peer SID"
    );
    Ok(buffer)
}

fn is_system(token: HANDLE) -> Result<bool> {
    let buffer = user(token)?;
    Ok(unsafe {
        IsWellKnownSid(
            (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            WinLocalSystemSid,
        )
    } != 0)
}

/// Pin both ends to installer-owned binaries and the current physical console.
/// A different local account, remote pipe client or similarly named executable cannot attach.
fn peer(pipe: HANDLE, session: u32, server: bool) -> Result<Handle> {
    ensure!(current_session()? == session, "console session changed");
    let mut pid = 0;
    let ok = unsafe {
        if server {
            GetNamedPipeServerProcessId(pipe, &mut pid)
        } else {
            GetNamedPipeClientProcessId(pipe, &mut pid)
        }
    };
    ensure!(ok != 0, "cannot identify console pipe peer");
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    ensure!(!process.0.is_null(), "console pipe peer exited");
    let mut actual_session = 0;
    ensure!(
        unsafe { ProcessIdToSessionId(pid, &mut actual_session) } != 0 && actual_session == session,
        "console pipe peer belongs to a different session"
    );
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    ensure!(
        unsafe { QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length) } != 0,
        "cannot identify console executable"
    );
    let path = PathBuf::from(String::from_utf16(&path[..length as usize])?);
    let expected = crate::installed_directory()?.join(if server {
        "desk-service.exe"
    } else {
        "desk-client.exe"
    });
    ensure!(
        path.canonicalize()? == expected.canonicalize()?,
        "console peer is not the installed DeskStream executable"
    );
    Ok(process)
}

pub(super) fn verify_server(pipe: HANDLE, session: u32) -> Result<()> {
    let _process = peer(pipe, session, true)?;
    // Ordinary users cannot reliably open a SYSTEM process token, even when
    // querying its image is allowed. Authenticate the kernel pipe's explicit
    // SYSTEM owner instead; clients cannot change that owner or create instances.
    ensure!(
        super::pipe::system_owned(pipe)?,
        "console service identity mismatch"
    );
    Ok(())
}

fn verify_client(pipe: HANDLE, session: u32, allow_system: bool) -> Result<String> {
    let process = peer(pipe, session, false)?;
    let token = process_token(process.0)?;
    if is_system(token.0)? {
        ensure!(allow_system, "enrollment requires the console user");
        return Ok("S-1-5-18".into());
    }
    let mut console_token = ptr::null_mut();
    ensure!(
        unsafe { WTSQueryUserToken(session, &mut console_token) } != 0,
        "console has no enrolled user"
    );
    let console_token = Handle(console_token);
    let actual = user(token.0)?;
    let expected = user(console_token.0)?;
    ensure!(
        unsafe {
            EqualSid(
                (*actual.as_ptr().cast::<TOKEN_USER>()).User.Sid,
                (*expected.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            )
        } != 0,
        "console pipe account mismatch"
    );
    let mut sid = ptr::null_mut();
    ensure!(unsafe { windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW(
        (*actual.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid) } != 0, "cannot read console owner");
    let length = (0..256).find(|&i| unsafe { *sid.add(i) == 0 });
    let owner = length.map(|length| unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(sid, length)) });
    unsafe { LocalFree(sid.cast()); }
    owner.context("invalid console owner SID")
}

/// Entry point used only by SCM's session child. It exposes no network listener.
pub fn run(session: u32, stop: &str) -> Result<()> {
    ensure!(
        current_session()? == session
            && is_system(process_token(unsafe { GetCurrentProcess() })?.0)?,
        "console helper requires the installed SYSTEM service in the active console session"
    );
    ensure!(
        std::env::current_exe()?.canonicalize()?
            == crate::installed_directory()?
                .join("desk-service.exe")
                .canonicalize()?,
        "console helper must run from the installed directory"
    );
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let pipe = Pipe::server(session)?;
    let enrollment_stop = stop.to_owned();
    std::thread::Builder::new().name("host-enrollment".into()).spawn(move || {
        let _ = enrollment_server(session, &enrollment_stop);
    })?;
    while !crate::service_stop_requested(stop).unwrap_or(true)
        && current_session().ok() == Some(session)
    {
        if !pipe.accept(stop)? {
            break;
        }
        if verify_client(pipe.raw(), session, true).is_ok() {
            let _ = serve(&pipe, session, stop);
        }
        pipe.disconnect();
    }
    Ok(())
}

/// Enrollment has a separate pipe so an active capture cannot block disabling unattended access.
fn enrollment_server(session: u32, stop: &str) -> Result<()> {
    let pipe = Pipe::enrollment_server(session)?;
    while !crate::service_stop_requested(stop).unwrap_or(true) && current_session().ok() == Some(session) {
        if !pipe.accept(stop)? { break; }
        if let Ok(owner) = verify_client(pipe.raw(), session, false) {
            let result = pipe.receive::<(PathBuf, Option<crate::host_enrollment::Enrollment>)>()
                .and_then(|(profile, value)| crate::host_enrollment::configure(&owner, &profile, value));
            let response = match result {
                Ok(()) => Response::success(),
                Err(error) => Response { ok: false, message: error.to_string(), geometry: None, jpeg: None, patch: None },
            };
            let _ = pipe.send(&response);
        }
        pipe.disconnect();
    }
    Ok(())
}

fn serve(pipe: &Pipe, session: u32, stop: &str) -> Result<()> {
    let mut capture = Capture::default();
    loop {
        let request: Request = pipe.receive()?;
        ensure!(
            current_session()? == session && !crate::service_stop_requested(stop)?,
            "console helper stopped"
        );
        let response = match request {
            Request::Status => Ok(Response::success()),
            Request::Frame { device, incremental } => capture.frame(&device, incremental),
            Request::Input { layout, input } => {
                capture.input(layout, input).map(|_| Response::success())
            }
        };
        let response = response.unwrap_or_else(|error| Response {
            ok: false,
            message: error.to_string(),
            geometry: None,
            jpeg: None,
            patch: None,
        });
        pipe.send(&response).context("console reply failed")?;
    }
}
