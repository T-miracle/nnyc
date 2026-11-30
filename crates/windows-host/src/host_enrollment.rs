//! Machine enrollment contains one device key, never an account token or Windows credential.
//! Only the installed helper may change it after authenticating the physical Windows owner.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{fs::{self, OpenOptions}, io::Read, os::windows::fs::{MetadataExt, OpenOptionsExt}, path::PathBuf};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Enrollment {
    pub server: String,
    pub device: String,
    pub secret: String,
    pub name: String,
    pub profile: PathBuf,
    pub privacy: bool,
    pub relay: bool,
    pub force_software: bool,
    pub lock_on_session_end: bool,
}
impl Drop for Enrollment { fn drop(&mut self) { self.secret.zeroize(); } }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub owner_sid: String,
    pub host: Enrollment,
}

fn path() -> Result<PathBuf> {
    let root = crate::installed_directory()?;
    crate::protected_file::validate_local_source(&root)?;
    crate::protected_file::protected_acl(&root, false)?;
    Ok(root.join("host-enrollment.json"))
}

impl Enrollment {
    fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.server).context("invalid host server")?;
        let local = url.host().is_some_and(|h| match h {
            url::Host::Ipv4(ip) => ip.is_loopback(),
            url::Host::Ipv6(ip) => ip.is_loopback(),
            url::Host::Domain(d) => d == "localhost",
        });
        ensure!(url.has_host() && (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.username().is_empty() && url.password().is_none() && url.query().is_none()
            && url.fragment().is_none() && url.path() == "/", "invalid host server origin");
        let device = uuid::Uuid::parse_str(&self.device)?;
        ensure!(device.get_version_num() == 4 && device.to_string() == self.device, "invalid device identity");
        let mut proof = Zeroizing::new([0u8; 32]);
        ensure!(self.secret.len() == 43 && URL_SAFE_NO_PAD.decode_slice(&self.secret, &mut proof[..]).ok() == Some(32), "invalid device proof");
        ensure!(!self.name.is_empty() && self.name.chars().count() <= 64 && !self.name.chars().any(char::is_control), "invalid host name");
        crate::protected_file::validate_local_source(&self.profile)?;
        Ok(())
    }
}

/// SYSTEM and administrators can read this file; ordinary clients send changes through authenticated IPC.
pub fn read() -> Result<Option<Config>> {
    let path = path()?;
    let mut file = match OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    crate::protected_file::protected_acl(&path, true)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 16384 && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0, "invalid machine enrollment");
    let mut bytes = Zeroizing::new(Vec::new());
    (&mut file).take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "machine enrollment exceeds limit");
    let config: Config = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid machine enrollment schema"))?;
    // The user profile can be temporarily unavailable before logon. It is not opened by SYSTEM.
    ensure!(config.owner_sid.starts_with("S-1-5-21-") || config.owner_sid.starts_with("S-1-12-1-"), "invalid enrolled Windows owner");
    Ok(Some(config))
}

pub(crate) fn configure(owner: &str, profile: &std::path::Path, enrollment: Option<Enrollment>) -> Result<()> {
    ensure!(owner != "S-1-5-18", "machine enrollment requires the authenticated Windows user");
    if let Some(prior) = read()? {
        if prior.owner_sid != owner || prior.host.profile != profile {
            ensure!(enrollment.is_none(), "另一 Windows 用户或设备配置已启用此电脑的开机被控");
            return Ok(());
        }
        if enrollment.as_ref() == Some(&prior.host) { return Ok(()); }
    }
    let path = path()?;
    if let Some(host) = enrollment {
        ensure!(host.profile == profile, "enrollment profile mismatch");
        host.validate()?;
        crate::protected_file::store(&path, &Config { owner_sid: owner.into(), host })?;
    } else {
        match fs::remove_file(&path) {
            Ok(()) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// The boot process uses only this installer-owned directory, never a user-provided working directory.
pub fn runtime_directory() -> Result<PathBuf> {
    let path = path()?.with_file_name("HostRuntime");
    fs::create_dir_all(&path)?;
    crate::protected_file::validate_local_source(&path)?;
    crate::protected_file::protected_acl(&path, false)?;
    Ok(path)
}
