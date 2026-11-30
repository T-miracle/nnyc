use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    /// Set only after checking the installed SYSTEM service role; never loaded from a user profile.
    #[serde(skip)]
    pub prelogin: bool,
    pub server: String,
    pub name: String,
    pub user: String,
    pub device: String,
    pub token: String,
    pub secret: String,
    pub allow: bool,
    pub privacy: bool,
    pub lock_on_session_end: bool,
    pub relay: bool,
    pub force_software: bool,
    pub show_connection_overlay: bool,
    pub last_controlled: Option<String>,
    pub device_quality: std::collections::BTreeMap<String, desk_client::quality::Quality>,
    pub device_limits: std::collections::BTreeMap<String, desk_stream_settings::VideoLimits>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            prelogin: false,
            server: "http://127.0.0.1:8787".into(),
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
            user: String::new(),
            device: String::new(),
            token: String::new(),
            secret: String::new(),
            allow: false,
            privacy: false,
            lock_on_session_end: false,
            relay: false,
            force_software: false,
            show_connection_overlay: true,
            last_controlled: None,
            device_quality: Default::default(),
            device_limits: Default::default(),
        }
    }
}
pub fn server_url(value: &str) -> Result<String> {
    let url = Url::parse(value.trim())?;
    let local = url.host_str().is_some_and(|h| {
        h == "localhost"
            || h.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        url.scheme() == "https" || (local && url.scheme() == "http"),
        "公网账号服务必须使用 HTTPS"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "请输入服务端根地址"
    );
    Ok(url.to_string().trim_end_matches('/').into())
}
#[cfg(windows)]
pub(crate) fn protect(input: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let src = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut dest: CRYPT_INTEGER_BLOB = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &src,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut dest,
            )
        } else {
            CryptUnprotectData(
                &src,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut dest,
            )
        }
    };
    ensure!(
        ok != 0,
        "Windows DPAPI: {}",
        std::io::Error::last_os_error()
    );
    let out = unsafe { std::slice::from_raw_parts(dest.pbData, dest.cbData as usize).to_vec() };
    unsafe {
        LocalFree(dest.pbData.cast());
    }
    Ok(out)
}
impl Settings {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("identity.dpapi");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        serde_json::from_slice(&protect(&fs::read(path)?, false)?).context("读取设备身份失败")
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&protect(&serde_json::to_vec(self)?, true)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join("identity.dpapi"))?;
        Ok(())
    }
}
pub fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("DeskStream")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_profile_shows_overlay_and_hidden_setting_survives_restart() -> Result<()> {
        let mut settings: Settings = serde_json::from_str(r#"{"name":"old-profile"}"#)?;
        assert!(settings.show_connection_overlay);
        settings.show_connection_overlay = false;
        let dir = tempfile::tempdir()?;
        settings.save(dir.path())?;
        assert!(!Settings::load(dir.path())?.show_connection_overlay);
        Ok(())
    }
}
