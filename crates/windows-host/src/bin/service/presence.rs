//! The boot credential authorizes a status POST only. Never consume a response body or a redirect.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    mem::size_of,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::FromRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};
use url::{Host, Url};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
};
use zeroize::{Zeroize, Zeroizing};

const FILE_NAME: &str = "startup-status.json";
const MAX_BYTES: u64 = 8192;
const PERIOD: Duration = Duration::from_secs(20);
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

fn wide(path: &OsStr) -> Vec<u16> {
    path.encode_wide().chain(Some(0)).collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    server: String,
    device_id: String,
    presence_secret: String,
}
impl Drop for Config {
    fn drop(&mut self) {
        self.presence_secret.zeroize();
    }
}

impl Config {
    fn endpoint(&self) -> Result<Url> {
        let mut url =
            Url::parse(&self.server).map_err(|_| anyhow::anyhow!("invalid status server URL"))?;
        let local = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            _ => false,
        };
        ensure!(
            url.has_host()
                && (url.scheme() == "https" || url.scheme() == "http" && local)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "status server must be an HTTPS origin or HTTP loopback origin"
        );
        url.set_path("/api/device-status");
        Ok(url)
    }

    fn read(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && meta.len() <= MAX_BYTES,
            "invalid status configuration file"
        );
        let mut raw = Zeroizing::new(Vec::new());
        (&mut file).take(MAX_BYTES + 1).read_to_end(&mut raw)?;
        ensure!(
            raw.len() as u64 <= MAX_BYTES,
            "status configuration too large"
        );
        let cfg: Self = serde_json::from_slice(&raw)
            .map_err(|_| anyhow::anyhow!("invalid status configuration schema"))?;
        cfg.endpoint()?;
        let id = uuid::Uuid::parse_str(&cfg.device_id).context("invalid device ID")?;
        ensure!(
            id.get_version_num() == 4 && id.to_string() == cfg.device_id,
            "invalid canonical device ID"
        );
        let mut bytes = Zeroizing::new([0u8; 32]);
        ensure!(
            cfg.presence_secret.len() == 43
                && URL_SAFE_NO_PAD
                    .decode_slice(cfg.presence_secret.as_bytes(), &mut bytes[..])
                    .ok()
                    == Some(32),
            "invalid status proof encoding"
        );
        Ok(cfg)
    }
}

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut value = ptr::null_mut();
    ensure!(
        unsafe { ConvertSidToStringSidW(sid, &mut value) } != 0,
        "cannot inspect installation trustee"
    );
    let _allocation = LocalAllocation(value.cast());
    let length = (0..256)
        .position(|i| unsafe { *value.add(i) } == 0)
        .context("invalid trustee SID")?;
    Ok(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(value, length)
    }))
}

fn trusted(sid: PSID) -> Result<bool> {
    ensure!(!sid.is_null(), "installation ACL has no owner");
    Ok(unsafe {
        IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            || sid_string(sid)? == TRUSTED_INSTALLER
    })
}

/// Accept only install directories owned by system administrators or TrustedInstaller that do not
/// grant modification privileges to other trustees. The credential file also excludes general read access.
fn protected_acl(path: &Path, private_file: bool) -> Result<()> {
    unsafe {
        let (mut owner, mut acl, mut descriptor) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let rc = GetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        );
        ensure!(rc == ERROR_SUCCESS, "cannot verify installation ACL ({rc})");
        let _allocation = LocalAllocation(descriptor);
        ensure!(
            trusted(owner)? && !acl.is_null(),
            "installation ownership or DACL is unsafe"
        );
        let mut mask = FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | FILE_DELETE_CHILD
            | DELETE
            | WRITE_DAC
            | WRITE_OWNER
            | GENERIC_WRITE
            | GENERIC_ALL;
        if private_file {
            mask |= FILE_READ_DATA | GENERIC_READ;
        }
        for i in 0..u32::from((*acl).AceCount) {
            let mut entry = ptr::null_mut();
            ensure!(
                GetAce(acl, i, &mut entry) != 0 && !entry.is_null(),
                "unreadable installation ACL"
            );
            let header = &*entry.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                || u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE
            {
                continue;
            }
            ensure!(
                u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE,
                "unsupported installation permission type"
            );
            let allowed = &*entry.cast::<ACCESS_ALLOWED_ACE>();
            if allowed.Mask & mask != 0 {
                ensure!(
                    trusted(ptr::addr_of!(allowed.SidStart).cast_mut().cast())?,
                    "unexpected trustee has access to startup status"
                );
            }
        }
    }
    Ok(())
}

fn installed_file() -> Result<PathBuf> {
    let directory = desk_windows::installed_directory()?;
    let executable = env::current_exe()?.canonicalize()?;
    ensure!(
        executable
            .as_os_str()
            .eq_ignore_ascii_case(directory.join("desk-service.exe").as_os_str()),
        "startup status requires the installed Program Files copy of DeskStream"
    );
    ensure!(
        fs::symlink_metadata(&directory)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "invalid installation directory"
    );
    protected_acl(&directory, false)?;
    Ok(directory.join(FILE_NAME))
}

fn validate_local_source(path: &Path) -> Result<()> {
    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => bail!("status input requires a local absolute path"),
        },
        _ => bail!("status input requires a local absolute path"),
    };
    ensure!(
        matches!(components.next(), Some(Component::RootDir)),
        "status input requires an absolute path"
    );
    let root = wide(OsStr::new(&format!("{}:\\", char::from(drive))));
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } == 3,
        "status input must be on a fixed local drive"
    );
    let mut parent = PathBuf::from(OsString::from_wide(&root[..root.len() - 1]));
    for c in components {
        let Component::Normal(name) = c else {
            bail!("invalid status input path")
        };
        ensure!(
            !name.encode_wide().any(|v| v == 58),
            "invalid status input path"
        );
        parent.push(name);
        ensure!(
            fs::symlink_metadata(&parent)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "linked status input paths are not supported"
        );
    }
    Ok(())
}

fn store(destination: &Path, config: &Config) -> Result<()> {
    let directory = destination.parent().context("missing install directory")?;
    let mut descriptor = ptr::null_mut();
    unsafe {
        ensure!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)"),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut()
            ) != 0,
            "cannot create protected status ACL"
        );
    }
    let _descriptor = LocalAllocation(descriptor);
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let mut temporary = tempfile::Builder::new()
        .prefix(".startup-")
        .suffix(".tmp")
        .make_in(directory, |path| unsafe {
            let handle = CreateFileW(
                wide(path.as_os_str()).as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                &security,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(handle))
        })?;
    protected_acl(temporary.path(), true)?;
    serde_json::to_writer(&mut temporary, config)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(destination)?;
    Ok(())
}

pub(super) fn configure(args: &[OsString]) -> Result<()> {
    let destination = installed_file()?;
    match args {
        [flag, path] if flag == "--enroll-status" => {
            let path = Path::new(path);
            validate_local_source(path)?;
            store(&destination, &Config::read(path)?)?;
        }
        [flag] if flag == "--disable-status" => match fs::remove_file(destination) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
        _ => bail!("expected --enroll-status <absolute path> or --disable-status"),
    }
    Ok(())
}

fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .resolve_to_addrs(
            "localhost",
            &[
                std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), 0),
                std::net::SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), 0),
            ],
        )
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(4))
        .build()?)
}

fn post(client: &Client, cfg: &Config) -> Result<()> {
    #[derive(Serialize)]
    struct Report<'a> {
        device_id: &'a str,
        device_secret: &'a str,
        state: &'static str,
    }
    let response = client
        .post(cfg.endpoint()?)
        .json(&Report {
            device_id: &cfg.device_id,
            device_secret: &cfg.presence_secret,
            state: "waiting_for_windows_login",
        })
        .send()
        .map_err(|_| anyhow::anyhow!("status endpoint unavailable"))?;
    ensure!(
        response.status() == StatusCode::NO_CONTENT,
        "startup status rejected (HTTP {})",
        response.status().as_u16()
    );
    Ok(())
}

fn send_once(
    path: &Path,
    client: &Client,
    permissions: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    permissions(path)?;
    let config = Config::read(path)?;
    post(client, &config)
}
pub(super) fn run(stop: Receiver<()>) {
    let run = || -> Result<()> {
        let path = installed_file()?;
        let client = http_client()?;
        let mut last_error = None;
        loop {
            let result = send_once(&path, &client, |p| protected_acl(p, true));
            let error = result.err().map(|e| e.to_string());
            if error != last_error
                && let Some(message) = &error
            {
                super::windows::log_event(message);
            }
            last_error = error;
            if !matches!(stop.recv_timeout(PERIOD), Err(RecvTimeoutError::Timeout)) {
                break;
            }
        }
        Ok(())
    };
    if run().is_err() {
        super::windows::log_event("startup status worker is unavailable for this installation");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

    const PROOF: &str = "YgXiXIruXYidfA0Dsp-UeOk_aiH48Cm1Bj17jtO4x4c";
    fn setup(dir: &Path, server: &str) -> PathBuf {
        let path = dir.join(FILE_NAME);
        fs::write(&path,serde_json::to_vec(&serde_json::json!({
            "server":server,"device_id":"9ea5a368-241d-4e99-ad4d-f9a917a1b3f5","presence_secret":PROOF,
        })).unwrap()).unwrap();
        path
    }
    fn serve_once(
        listener: TcpListener,
        response: String,
    ) -> thread::JoinHandle<serde_json::Value> {
        thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < until =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    result => panic!("local heartbeat missing: {result:?}"),
                }
            };
            // Accepted Windows sockets can inherit the nonblocking listener mode.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&mut stream);
            let mut first = String::new();
            request.read_line(&mut first).unwrap();
            assert_eq!(first, "POST /api/device-status HTTP/1.1\r\n");
            let mut bytes = None;
            loop {
                let mut header = String::new();
                assert!(request.read_line(&mut header).unwrap() > 0 && header.len() < 4096);
                if header == "\r\n" {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                assert!(
                    !name.eq_ignore_ascii_case("Authorization")
                        && !name.eq_ignore_ascii_case("Cookie")
                );
                if name.eq_ignore_ascii_case("Content-Length") {
                    bytes = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let bytes = bytes.unwrap();
            assert!(bytes < 1024);
            let mut body = vec![0; bytes];
            request.read_exact(&mut body).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            serde_json::from_slice(&body).unwrap()
        })
    }

    #[test]
    fn prelogon_heartbeat_posts_only_scoped_fields_and_rereads_removed_config() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path = setup(
            tmp.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );
        let worker = serve_once(
            listener,
            "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".into(),
        );
        let client = http_client().unwrap();
        send_once(&path, &client, |p| {
            assert_eq!(p, path);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            worker.join().unwrap(),
            serde_json::json!({"device_id":"9ea5a368-241d-4e99-ad4d-f9a917a1b3f5","device_secret":PROOF,"state":"waiting_for_windows_login"})
        );
        fs::remove_file(&path).unwrap();
        send_once(&path, &client, |_| panic!("disabled configuration read")).unwrap();
    }

    #[test]
    fn endpoint_redirect_never_receives_proof_and_unsigned_web_origins_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let trap = TcpListener::bind("127.0.0.1:0").unwrap();
        trap.set_nonblocking(true).unwrap();
        let path = setup(
            tmp.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );
        let reply = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            trap.local_addr().unwrap()
        );
        let worker = serve_once(listener, reply);
        assert!(send_once(&path, &http_client().unwrap(), |_| Ok(())).is_err());
        worker.join().unwrap();
        assert_eq!(trap.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        for server in [
            "http://example.org",
            "https://user:password@example.org",
            "https://example.org/path",
            "https://example.org/?x=1",
            "ftp://127.0.0.1",
        ] {
            assert!(Config::read(&setup(tmp.path(), server)).is_err());
        }
    }

    /// The installed client needs to display the disable action without opening the private proof.
    #[test]
    fn ordinary_user_can_find_enrollment_filename_without_reading_proof() {
        use std::os::windows::io::AsRawHandle;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, b"fixture").unwrap();
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .open(&path)
            .unwrap();
        unsafe {
            let mut original = ptr::null_mut();
            let rc = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut original,
            );
            assert_eq!(rc, ERROR_SUCCESS);
            let _original = LocalAllocation(original);
            let mut restricted = ptr::null_mut();
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    windows_sys::core::w!("D:P(A;;FA;;;SY)(A;;FA;;;BA)"),
                    SDDL_REVISION_1,
                    &mut restricted,
                    ptr::null_mut()
                ),
                0
            );
            let _restricted = LocalAllocation(restricted);
            assert_ne!(
                SetKernelObjectSecurity(
                    file.as_raw_handle(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    restricted
                ),
                0
            );
            let is_file = path.is_file();
            let listed = fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .any(|e| e.file_name() == FILE_NAME);
            let readable = File::open(&path).is_ok();
            let elevated = windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0;
            assert_ne!(
                SetKernelObjectSecurity(
                    file.as_raw_handle(),
                    DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                    original
                ),
                0
            );
            println!("elevated={elevated} is_file={is_file} listed={listed} readable={readable}");
            assert!(listed && is_file);
            if !elevated {
                assert!(!readable);
            }
        }
    }
    #[test]
    fn invalid_or_oversized_configuration_is_rejected_without_disclosing_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let path = setup(tmp.path(), "https://signal.example");
        assert!(Config::read(&path).is_ok());
        let mut valid: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        valid["device_secret"] = serde_json::json!(PROOF);
        fs::write(&path, serde_json::to_vec(&valid).unwrap()).unwrap();
        let problem = Config::read(&path).err().unwrap().to_string();
        assert!(!problem.contains(PROOF));
        fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(Config::read(&path).is_err());
        assert!(validate_local_source(Path::new(r"\\server\share\status.json")).is_err());
        assert!(validate_local_source(Path::new("relative.json")).is_err());
    }
}
