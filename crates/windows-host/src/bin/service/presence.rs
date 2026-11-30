//! The boot credential authorizes a status POST only. Never consume a response body or a redirect.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};
use url::{Host, Url};
use windows_sys::Win32::Storage::FileSystem::*;
use zeroize::{Zeroize, Zeroizing};

const FILE_NAME: &str = "startup-status.json";
const MAX_BYTES: u64 = 8192;
const PERIOD: Duration = Duration::from_secs(20);
use desk_windows::protected_file::{protected_acl, validate_local_source, store};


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
        io::{BufRead, BufReader, Write},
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
