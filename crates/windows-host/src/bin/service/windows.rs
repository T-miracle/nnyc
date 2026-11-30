//! SCM supervises the ordinary user host and a local SYSTEM console component.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    System::{Environment::*, EventLog::*, JobObjects::*, RemoteDesktop::*, Threading::*},
};

const SERVICE: &str = "DeskStreamHost";
const RESTART_DELAY: Duration = Duration::from_secs(5);
const STOP_WAIT_MS: u32 = 8_000;

pub(super) fn dispatch() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [flag, session, stop] = args.as_slice()
        && flag == "--console-helper"
    {
        return desk_windows::console::run(
            session.to_str().context("invalid console session")?.parse()?,
            stop.to_str().context("invalid service lifetime")?,
        );
    }
    if let [flag] = args.as_slice() {
        if flag == "--remove-builtin-display" {
            if desk_windows::remove_builtin_display()? { std::process::exit(3010); }
            return Ok(());
        }
        if flag == "--active-displays" {
            println!("{}", serde_json::to_string(&desk_windows::monitors()?)?);
            return Ok(());
        }
        if flag == "--has-builtin-display-target" {
            if !desk_windows::has_builtin_display_target()? { std::process::exit(2); }
            return Ok(());
        }
        if flag == "--check-privacy-display" {
            println!("{}", desk_windows::privacy_display_report()?);
            return Ok(());
        }
        if flag == "--has-privacy-display" {
            if !desk_windows::has_privacy_display()? {
                std::process::exit(2);
            }
            return Ok(());
        }
    }
    if args
        .first()
        .is_some_and(|flag| flag == "--enroll-status" || flag == "--disable-status")
    {
        let mut token = ptr::null_mut();
        win_ok(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        let token = Handle(token);
        ensure!(
            token_info::<TOKEN_ELEVATION>(token.0, TokenElevation)?.TokenIsElevated != 0
                && token_info::<u32>(token.0, TokenSessionId)? != 0
                && unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } != 0,
            "startup status enrollment requires an elevated interactive administrator"
        );
        return super::presence::configure(&args);
    }
    if let [flag, path, generation] = args.as_slice()
        && flag == "--recover-display"
    {
        let mut token = ptr::null_mut();
        win_ok(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        let token = Handle(token);
        ensure!(
            token_info::<TOKEN_ELEVATION>(token.0, TokenElevation)?.TokenIsElevated == 0
                && token_info::<u32>(token.0, TokenSessionId)? != 0,
            "watchdog requires an ordinary logged-on user"
        );
        return desk_windows::watch_display(
            PathBuf::from(path),
            generation.to_str().context("invalid generation")?,
        );
    }
    service_dispatcher::start(SERVICE, service_entry)
        .context("start DeskStreamHost through Windows Service Control Manager")
}
define_windows_service!(service_entry, service_main);

fn service_main(_args: Vec<OsString>) {
    if let Err(error) = run() {
        log_event(&format!("{error:#}"));
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}
fn win_ok(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn log_event(message: &str) {
    unsafe {
        let source = RegisterEventSourceW(ptr::null(), wide(OsStr::new(SERVICE)).as_ptr());
        if !source.is_null() {
            let text = wide(OsStr::new(message));
            ReportEventW(
                source,
                EVENTLOG_WARNING_TYPE,
                0,
                1,
                ptr::null_mut(),
                1,
                0,
                &text.as_ptr(),
                ptr::null(),
            );
            DeregisterEventSource(source);
        }
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct UserEnvironment(*mut core::ffi::c_void);
impl Drop for UserEnvironment {
    fn drop(&mut self) {
        unsafe {
            DestroyEnvironmentBlock(self.0);
        }
    }
}

fn profile_argument(args: impl IntoIterator<Item = OsString>) -> Result<Option<PathBuf>> {
    let args: Vec<_> = args.into_iter().collect();
    match args.as_slice() {
        [] => Ok(None),
        [flag, path] if flag == "--profile" && Path::new(path).is_absolute() => {
            Ok(Some(path.into()))
        }
        _ => bail!("service accepts only --profile <absolute path>"),
    }
}

/// Quote Windows command arguments including trailing backslashes and embedded quotes.
fn command_line(args: &[&OsStr]) -> Vec<u16> {
    let mut output = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        if i != 0 {
            output.push(32);
        }
        output.push(34);
        let mut slashes = 0;
        for ch in arg.encode_wide() {
            if ch == 92 {
                slashes += 1;
                continue;
            }
            let count = if ch == 34 { slashes * 2 + 1 } else { slashes };
            output.extend(std::iter::repeat_n(92, count));
            slashes = 0;
            output.push(ch);
        }
        output.extend(std::iter::repeat_n(92, slashes * 2));
        output.push(34);
    }
    output.push(0);
    output
}

fn token_info<T: Default>(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<T> {
    let mut item = T::default();
    let mut size = 0;
    win_ok(unsafe {
        GetTokenInformation(
            token,
            class,
            (&mut item as *mut T).cast(),
            size_of::<T>() as u32,
            &mut size,
        )
    })?;
    ensure!(
        size as usize == size_of::<T>(),
        "unexpected token information size"
    );
    Ok(item)
}

fn ordinary_token(session: u32) -> Result<Handle> {
    let mut token = ptr::null_mut();
    win_ok(unsafe { WTSQueryUserToken(session, &mut token) })
        .context("no authenticated Windows console user token")?;
    let mut token = Handle(token);
    if token_info::<TOKEN_ELEVATION>(token.0, TokenElevation)?.TokenIsElevated != 0 {
        let limited: TOKEN_LINKED_TOKEN = token_info(token.0, TokenLinkedToken)
            .context("this Windows account has no ordinary token")?;
        token = Handle(limited.LinkedToken);
    }
    ensure!(
        token_info::<TOKEN_ELEVATION>(token.0, TokenElevation)?.TokenIsElevated == 0
            && token_info::<u32>(token.0, TokenUIAccess)? == 0
            && token_info::<u32>(token.0, TokenSessionId)? == session,
        "refusing elevated, UIAccess or wrong-session user token"
    );
    Ok(token)
}

/// The child user can observe the random event. Only SYSTEM can signal it.
fn stop_event() -> Result<(String, Handle)> {
    let name = format!(r"Global\DeskStreamStop-{}", uuid::Uuid::new_v4());
    unsafe {
        let mut sd = ptr::null_mut();
        win_ok(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(OsStr::new("D:P(A;;GA;;;SY)(A;;0x00100000;;;AU)")).as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        ))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let event = CreateEventW(&attributes, 1, 0, wide(OsStr::new(&name)).as_ptr());
        let error = io::Error::last_os_error();
        LocalFree(sd);
        if event.is_null() {
            return Err(error.into());
        }
        let event = Handle(event);
        ensure!(
            error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32),
            "stop event name collision"
        );
        Ok((name, event))
    }
}

struct Child {
    process: Handle,
    stop: Handle,
    session: u32,
}

/// The job closes on service exit or crash, including when a child stalls in Windows I/O.
struct ConsoleChild {
    process: Handle,
    stop: Handle,
    _job: Handle,
    session: u32,
}

struct LocalDescriptor(*mut core::ffi::c_void);
impl LocalDescriptor {
    fn from_sddl(sddl: &str) -> Result<Self> {
        let mut descriptor = ptr::null_mut();
        win_ok(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(OsStr::new(sddl)).as_ptr(), SDDL_REVISION_1, &mut descriptor, ptr::null_mut()) })?;
        Ok(Self(descriptor))
    }
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0, bInheritHandle: 0 }
    }
}
impl Drop for LocalDescriptor {
    fn drop(&mut self) { unsafe { LocalFree(self.0); } }
}

impl ConsoleChild {
    fn launch(session: u32) -> Result<Self> {
        Self::launch_kind(session, false)
    }
    fn launch_kind(session: u32, boot: bool) -> Result<Self> {
        let service = env::current_exe()?;
        ensure!(service.canonicalize()? == desk_windows::installed_directory()?.join("desk-service.exe").canonicalize()?,
            "console helper requires an installed service");
        let exe = if boot { service.with_file_name("desk-client.exe") } else { service };
        let (event_name, stop) = stop_event()?;
        let session_arg = session.to_string();
        let mut command = if boot {
            command_line(&[exe.as_os_str(), OsStr::new("--prelogin-host"), OsStr::new("--service-stop-event"), OsStr::new(&event_name)])
        } else { command_line(&[exe.as_os_str(), OsStr::new("--console-helper"),
            OsStr::new(&session_arg), OsStr::new(&event_name)]) };
        unsafe {
            let mut service_token = ptr::null_mut();
            win_ok(OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES, &mut service_token))?;
            let service_token = Handle(service_token);
            let mut luid = LUID::default();
            win_ok(LookupPrivilegeValueW(ptr::null(), SE_TCB_NAME, &mut luid))?;
            let privileges = TOKEN_PRIVILEGES { PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
            win_ok(AdjustTokenPrivileges(service_token.0, 0, &privileges, 0, ptr::null_mut(), ptr::null_mut()))?;
            ensure!(GetLastError() != ERROR_NOT_ALL_ASSIGNED, "service lacks session-management privilege");
            // Let the ordinary client verify the helper image. SYSTEM identity is
            // proved by kernel pipe ownership; its process token remains private.
            let process_security = LocalDescriptor::from_sddl("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00101000;;;AU)")?;
            let mut primary = ptr::null_mut();
            win_ok(DuplicateTokenEx(service_token.0, TOKEN_ALL_ACCESS, ptr::null(), SecurityImpersonation, TokenPrimary, &mut primary))?;
            let primary = Handle(primary);
            win_ok(SetTokenInformation(primary.0, TokenSessionId, (&session as *const u32).cast(), size_of::<u32>() as u32))?;
            let job = Handle(CreateJobObjectW(ptr::null(), ptr::null()));
            ensure!(!job.0.is_null(), "console lifetime job failed");
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            win_ok(SetInformationJobObject(job.0, JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of_val(&limits) as u32))?;
            let mut environment = ptr::null_mut();
            win_ok(CreateEnvironmentBlock(&mut environment, primary.0, 0))?;
            let environment = UserEnvironment(environment);
            let no_user = desk_windows::console_username(session).is_ok_and(|s| s.is_empty());
            let mut desktop = wide(OsStr::new(if no_user { r"winsta0\Winlogon" } else { r"winsta0\default" }));
            let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: desktop.as_mut_ptr(), ..Default::default() };
            let mut process = PROCESS_INFORMATION::default();
            win_ok(CreateProcessAsUserW(primary.0, wide(exe.as_os_str()).as_ptr(), command.as_mut_ptr(),
                &process_security.attributes(), ptr::null(), 0, CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
                environment.0, wide(exe.parent().context("service directory missing")?.as_os_str()).as_ptr(),
                &startup, &mut process))?;
            let process_handle = Handle(process.hProcess);
            let thread = Handle(process.hThread);
            if AssignProcessToJobObject(job.0, process_handle.0) == 0 {
                TerminateProcess(process_handle.0, ERROR_PROCESS_ABORTED);
                bail!("cannot attach console helper lifetime");
            }
            ensure!(ResumeThread(thread.0) != u32::MAX, "cannot start console helper");
            Ok(Self { process: process_handle, stop, _job: job, session })
        }
    }

    fn exited(&self) -> bool { unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 } }

    fn shutdown(self) {
        unsafe { SetEvent(self.stop.0); WaitForSingleObject(self.process.0, STOP_WAIT_MS); }
    }
}

impl Child {
    fn launch(session: u32, profile: Option<&Path>) -> Result<Self> {
        let user = ordinary_token(session)?;
        let exe = env::current_exe()?.with_file_name("desk-client.exe");
        let cwd = exe.parent().context("service directory unavailable")?;
        let (event_name, stop) = stop_event()?;
        let mut args: Vec<&OsStr> = vec![
            exe.as_os_str(),
            OsStr::new("--background-host"),
            OsStr::new("--service-stop-event"),
            OsStr::new(&event_name),
        ];
        if let Some(p) = profile {
            args.extend([OsStr::new("--profile"), p.as_os_str()]);
        }
        let mut cmd = command_line(&args);
        let mut desktop = wide(OsStr::new(r"winsta0\default"));
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        unsafe {
            let mut environment = ptr::null_mut();
            win_ok(CreateEnvironmentBlock(&mut environment, user.0, 0))?;
            let environment = UserEnvironment(environment);
            let mut process = PROCESS_INFORMATION::default();
            win_ok(CreateProcessAsUserW(
                user.0,
                wide(exe.as_os_str()).as_ptr(),
                cmd.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                environment.0,
                wide(cwd.as_os_str()).as_ptr(),
                &startup,
                &mut process,
            ))
            .context("start desk-client.exe as ordinary console user")?;
            CloseHandle(process.hThread);
            Ok(Self {
                process: Handle(process.hProcess),
                stop,
                session,
            })
        }
    }

    fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 }
    }

    fn shutdown(self) {
        unsafe {
            if SetEvent(self.stop.0) == 0 {
                log_event("could not signal user host stop event");
            }
            if WaitForSingleObject(self.process.0, STOP_WAIT_MS) != WAIT_OBJECT_0 {
                log_event("user host is still completing local recovery; stop remains requested");
            }
        }
    }
}

fn run() -> Result<()> {
    let (stop, shutdown) = mpsc::channel();
    let status = service_control_handler::register(SERVICE, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let report = |state, exit| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(exit),
            checkpoint: u32::from(state == ServiceState::StopPending),
            wait_hint: Duration::from_secs(if state == ServiceState::StopPending {
                12
            } else {
                0
            }),
            process_id: None,
        })
    };
    let profile = match profile_argument(env::args_os().skip(1)) {
        Ok(profile) => profile,
        Err(error) => {
            report(ServiceState::Stopped, ERROR_INVALID_PARAMETER)?;
            return Err(error);
        }
    };
    report(ServiceState::Running, 0)?;
    let (status_stop, status_stopped) = mpsc::channel();
    let presence = std::thread::Builder::new()
        .name("desk-boot-presence".into())
        .spawn(move || super::presence::run(status_stopped))?;
    let mut child: Option<Child> = None;
    let mut boot_host: Option<ConsoleChild> = None;
    let mut console: Option<ConsoleChild> = None;
    let mut console_retry = Instant::now();
    let mut console_problem = None;
    let mut next_attempt = Instant::now();
    let mut last_problem = None;
    loop {
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        let enrollment = desk_windows::host_enrollment::read().ok().flatten();
        let no_user = desk_windows::console_username(session).is_ok_and(|s| s.is_empty());
        let boot_wanted = enrollment.is_some() && no_user && session != 0 && session != u32::MAX;
        if boot_host.as_ref().is_some_and(|c| !boot_wanted || c.session != session || c.exited()) {
            boot_host.take().unwrap().shutdown();
            next_attempt = Instant::now();
        }
        if console.as_ref().is_some_and(|c| c.session != session || c.exited()) {
            console.take().unwrap().shutdown();
            console_retry = Instant::now() + RESTART_DELAY;
        }
        if session != u32::MAX && session != 0 && console.is_none() && Instant::now() >= console_retry {
            match ConsoleChild::launch(session) {
                Ok(started) => { console = Some(started); console_problem = None; }
                Err(error) => {
                    let message = format!("Native console: {error:#}");
                    if console_problem.as_ref() != Some(&message) { log_event(&message); console_problem = Some(message); }
                }
            }
            console_retry = Instant::now() + RESTART_DELAY;
        }
        if child
            .as_ref()
            .is_some_and(|c| c.session != session || c.exited())
            && let Some(old) = child.take()
        {
            if !old.exited() {
                old.shutdown();
            }
            next_attempt = Instant::now() + RESTART_DELAY;
        }
        if boot_wanted && boot_host.is_none() && Instant::now() >= next_attempt && console.is_some() {
            match ConsoleChild::launch_kind(session, true) {
                Ok(started) => { boot_host = Some(started); last_problem = None; }
                Err(error) => {
                    let message = format!("Boot host: {error:#}");
                    if last_problem.as_ref() != Some(&message) { log_event(&message); last_problem = Some(message); }
                }
            }
            next_attempt = Instant::now() + RESTART_DELAY;
        }
        let owner_matches = enrollment.as_ref().is_none_or(|cfg| console_owner_matches(session, &cfg.owner_sid));
        if !no_user && owner_matches && session != u32::MAX && session != 0 && child.is_none() && Instant::now() >= next_attempt
        {
            let owner_profile = enrollment.as_ref().map(|cfg| cfg.host.profile.as_path()).or(profile.as_deref());
            match Child::launch(session, owner_profile) {
                Ok(started) => {
                    child = Some(started);
                    last_problem = None;
                }
                Err(error) => {
                    let text = format!("{error:#}");
                    if last_problem.as_ref() != Some(&text) {
                        log_event(&text);
                        last_problem = Some(text);
                    }
                }
            }
            next_attempt = Instant::now() + RESTART_DELAY;
        }
        if !matches!(
            shutdown.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    report(ServiceState::StopPending, 0)?;
    if let Some(boot) = boot_host { boot.shutdown(); }
    if let Some(console) = console { console.shutdown(); }
    let _ = status_stop.send(());
    if let Some(c) = child {
        c.shutdown();
    }
    let _ = presence.join();
    report(ServiceState::Stopped, 0)?;
    Ok(())
}

/// Do not hand a device enrolled by one Windows account to a different signed-in account.
fn console_owner_matches(session: u32, expected: &str) -> bool {
    let Ok(token) = ordinary_token(session) else { return false; };
    unsafe {
        let mut user = [0usize; 128];
        let mut used = 0;
        if GetTokenInformation(token.0, TokenUser, user.as_mut_ptr().cast(), size_of_val(&user) as u32, &mut used) == 0 { return false; }
        let mut sid = ptr::null_mut();
        if ConvertSidToStringSidW((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid) == 0 { return false; }
        let matches = (0..256).find(|&i| *sid.add(i) == 0).is_some_and(|len| String::from_utf16_lossy(std::slice::from_raw_parts(sid, len)) == expected);
        LocalFree(sid.cast());
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_relative_service_profiles() {
        assert!(profile_argument(["--profile".into(), "config".into()]).is_err());
        assert!(profile_argument(["--profile".into(), r"C:\Users\中文\config".into()]).is_ok());
    }
    #[test]
    fn quotes_trailing_slash_without_consuming_delimiter() {
        let command = command_line(&[OsStr::new("app"), OsStr::new("C:\\My Files\\")]);
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            "\"app\" \"C:\\My Files\\\\\""
        );
    }
}
