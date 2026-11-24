use crate::profile::Settings;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{GetExitCodeProcess, WaitForSingleObject},
    UI::{
        Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

/// Only the proof for reporting machine presence leaves the user's DPAPI-protected profile.
fn presence_proof(secret: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"deskstream:presence:v1:");
    h.update(Sha256::digest(secret.as_bytes()));
    URL_SAFE_NO_PAD.encode(h.finalize())
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn installed_helper() -> Result<PathBuf> {
    let exe = std::env::current_exe()?.with_file_name("desk-service.exe");
    let installed = desk_windows::installed_directory()?.join("desk-service.exe");
    ensure!(
        installed.is_file()
            && exe
                .canonicalize()?
                .as_os_str()
                .eq_ignore_ascii_case(installed.as_os_str()),
        "请在安装版中配置开机状态"
    );
    Ok(exe)
}
pub fn available() -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *INSTALLED.get_or_init(|| installed_helper().is_ok())
}
pub fn configure(settings: &Settings, profile: &Path, enabled: bool) -> Result<()> {
    let exe = installed_helper()?;
    let mut file = None;
    let args = if enabled {
        ensure!(
            !settings.device.is_empty() && !settings.secret.is_empty() && settings.allow,
            "请先登录并允许本机被控"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix("enroll-status-")
            .suffix(".json")
            .tempfile_in(profile)?;
        let body = json!({"server":settings.server,"device_id":settings.device,"presence_secret":presence_proof(&settings.secret)});
        serde_json::to_writer(tmp.as_file_mut(), &body)?;
        tmp.flush()?;
        let args = format!("--enroll-status \"{}\"", tmp.path().display());
        file = Some(tmp);
        args
    } else {
        "--disable-status".into()
    };
    let verb = wide("runas");
    let target = wide(exe.to_str().context("无效应用路径")?);
    let params = wide(&args);
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: target.as_ptr(),
        lpParameters: params.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    ensure!(
        unsafe { ShellExecuteExW(&mut launch) } != 0,
        "管理员授权未完成：{}",
        std::io::Error::last_os_error()
    );
    ensure!(!launch.hProcess.is_null(), "无法取得配置程序状态");
    let mut code = 1;
    let completed = unsafe {
        let result = WaitForSingleObject(launch.hProcess, 30_000);
        GetExitCodeProcess(launch.hProcess, &mut code);
        CloseHandle(launch.hProcess);
        result == WAIT_OBJECT_0
    };
    drop(file);
    ensure!(completed && code == 0, "开机状态配置未完成（{code}）");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn produces_server_compatible_presence_only_proof() {
        assert_eq!(
            presence_proof(&"A".repeat(43)),
            "YgXiXIruXYidfA0Dsp-UeOk_aiH48Cm1Bj17jtO4x4c"
        );
    }
}
