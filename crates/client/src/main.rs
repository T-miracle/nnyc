#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(windows)]
mod boot_status;
#[cfg(windows)]
mod branding;
#[cfg(windows)]
mod host_service;
#[cfg(windows)]
mod keyboard;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod profile;
#[cfg(windows)]
mod lock_console;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod surface;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
#[derive(clap::Parser)]
#[command(
    name = "desk-client",
    version,
    about = "NN远程 Windows 远程桌面"
)]
struct Args {
    #[arg(long)]
    profile: Option<std::path::PathBuf>,
    #[arg(long)]
    background_host: bool,
    /// Installed SYSTEM-only host for the Windows sign-in session.
    #[arg(long, requires = "service_stop_event", conflicts_with_all = ["profile", "viewer_only", "lab", "console", "background_host", "session_report", "check_lock_console", "check_session_notifications"])]
    prelogin_host: bool,
    /// Check the installed, authenticated native console component without capturing its screen.
    #[arg(long, conflicts_with_all = ["lab","viewer_only","console","background_host"])]
    check_lock_console: bool,
    /// Verify Windows session notifications independently of an installed host service.
    #[arg(long, conflicts_with_all = ["lab","viewer_only","console","background_host","check_lock_console"])]
    check_session_notifications: bool,
    #[arg(long)]
    service_stop_event: Option<String>,
    /// Run the same session engine over local stdin/stdout for integration testing.
    #[arg(long)]
    console: bool,
    /// Loopback-only diagnostics: isolates input, clipboard and lock effects from the physical session.
    #[arg(long, requires = "profile")]
    lab: bool,
    /// Record sanitized media measurements from the ordinary foreground GUI to a new JSONL file.
    #[arg(long, conflicts_with_all = ["console", "background_host"])]
    session_report: Option<std::path::PathBuf>,
    /// Record negotiation milestones from an outbound console session to a new JSONL file.
    #[arg(long, requires_all = ["console", "viewer_only"], conflicts_with = "session_report")]
    handshake_report: Option<std::path::PathBuf>,
    /// Only initiate outbound control sessions from this profile.
    #[arg(long, conflicts_with_all = ["lab", "background_host"])]
    viewer_only: bool,
}

#[cfg(all(windows, test))]
#[test]
fn handshake_reports_require_console_and_outbound_profile() {
    use clap::Parser;
    let parse = |flags: &[&str]| {
        Args::try_parse_from(
            [
                "desk-client",
                "--profile",
                "profile",
                "--handshake-report",
                "trace.jsonl",
            ]
            .into_iter()
            .chain(flags.iter().copied()),
        )
    };
    assert!(parse(&["--viewer-only", "--console"]).is_ok());
    assert!(parse(&["--viewer-only"]).is_err());
    assert!(parse(&["--console"]).is_err());
    assert!(
        parse(&[
            "--viewer-only",
            "--console",
            "--session-report",
            "gui.jsonl"
        ])
        .is_err()
    );
}
#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use anyhow::ensure;
    use clap::Parser;
    use std::{
        io::BufRead,
        sync::{Arc, Mutex},
    };
    let args = Args::parse();
    if !args.console {
        // GPUI's topmost DirectComposition target covers child HWNDs, including
        // the D3D11 video sink. Its HWND swap chain composes below those children.
        // This process-local setting is applied on Windows before startup threads.
        unsafe { std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1") };
    }
    let controller_install = !args.lab && std::env::current_exe().ok()
        .and_then(|exe| exe.parent()?.canonicalize().ok())
        .zip(desk_windows::installed_directory().ok()).is_some_and(|(current, installed)| current == installed)
        && windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\DeskStream\HostComponents").ok()
            .and_then(|key| key.get_u32("ViewerOnly").ok()) == Some(1);
    if controller_install && args.background_host { return Ok(()); }
    let viewer_only = args.viewer_only || controller_install;
    let explicit_profile = args.profile.is_some();
    let boot = if args.prelogin_host {
        ensure!(!viewer_only && host_service::installed() && desk_windows::current_user_sid()? == "S-1-5-18",
            "开机被控只能由已安装的 Windows 服务启动");
        Some(desk_windows::host_enrollment::read()?.ok_or_else(|| anyhow::anyhow!("本机尚未允许开机被控"))?)
    } else { None };
    let dir = if boot.is_some() { desk_windows::host_enrollment::runtime_directory()? } else { args.profile.unwrap_or_else(|| if viewer_only {
        profile::default_dir().join("Viewer")
    } else { profile::default_dir() }) };
    if args.check_lock_console || args.check_session_notifications {
        println!("{}", desk_windows::ConsoleNotifications::diagnose()?);
        if args.check_lock_console {
            let _component = desk_windows::console::Client::connect()?;
            println!("内置 Windows 登录组件已就绪");
        }
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("running.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) if !args.console => {
            ensure!(
                args.session_report.is_none() && !(viewer_only && explicit_profile),
                "该配置已运行，请先退出客户端再开始测量"
            );
            if !args.background_host {
                std::fs::write(dir.join("activate-window"), [])?;
            }
            return Ok(());
        }
        Err(e) => return Err(anyhow::anyhow!("无法独占设备配置：{e}")),
    }
    let settings = if let Some(config) = boot {
        let host = &config.host;
        profile::Settings { prelogin: true, allow: true, server: host.server.clone(), name: host.name.clone(),
            device: host.device.clone(), secret: host.secret.clone(), privacy: host.privacy, relay: host.relay,
            force_software: host.force_software, lock_on_session_end: host.lock_on_session_end, ..Default::default() }
    } else { profile::Settings::load(&dir)? };
    if viewer_only {
        ensure!(
            !settings.allow && !dir.join("display-state.json").try_exists()?,
            "请使用独立的主控配置目录"
        );
    }
    if args.background_host && (!settings.allow || settings.token.is_empty()) {
        return Ok(());
    }
    if args.lab {
        ensure!(
            url::Url::parse(&settings.server)?
                .host()
                .is_some_and(|host| match host {
                    url::Host::Ipv4(ip) => ip.is_loopback(),
                    url::Host::Ipv6(ip) => ip.is_loopback(),
                    url::Host::Domain(d) => d == "localhost",
                }),
            "单机测试配置仅允许回环账号服务"
        );
    }
    let view = Arc::new(Mutex::new(runtime::View::default()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let state = view.clone();
    let cfg = settings.clone();
    let _enrollment = if !viewer_only && !args.lab && !args.prelogin_host { host_service::watch(dir.clone()) } else { None };
    let report = match (args.session_report, args.handshake_report) {
        (Some(path), _) => Some(runtime::Report::Gui(std::fs::File::create_new(path)?)),
        (_, Some(path)) => Some(runtime::Report::Console(std::fs::File::create_new(path)?)),
        _ => None,
    };
    let thread = std::thread::spawn(move || -> anyhow::Result<()> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let mut engine = runtime::Engine::new(dir, cfg, state, args.lab, args.service_stop_event)?;
        engine.report = report;
        engine.view.viewer_only = viewer_only;
        rt.block_on(engine.run(rx));
        Ok(())
    });
    if args.prelogin_host {
        // The service owns this process lifetime. It must never create a launcher,
        // open user profiles, or promote itself to ordinary desktop capture.
        thread.join().map_err(|_| anyhow::anyhow!("开机被控线程异常退出"))??;
        return Ok(());
    } else if args.console {
        println!("{}", serde_json::json!({"type":"ready"}));
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            if line.len() > 256 * 1024 {
                break;
            }
            let value: serde_json::Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    println!(
                        "{}",
                        serde_json::json!({"type":"error","message":e.to_string()})
                    );
                    continue;
                }
            };
            if value["cmd"] == "inspect" {
                println!(
                    "{}",
                    serde_json::json!({"type":"view","view":&*view.lock().unwrap()})
                );
                continue;
            }
            match serde_json::from_value::<runtime::Command>(value) {
                Ok(cmd) => {
                    let quit = matches!(cmd, runtime::Command::Quit);
                    if tx.send(cmd).is_err() || quit {
                        break;
                    }
                }
                Err(e) => println!(
                    "{}",
                    serde_json::json!({"type":"error","message":e.to_string()})
                ),
            }
        }
    } else {
        ui::run(settings, view, tx.clone(), args.background_host);
    }
    let _ = tx.send(runtime::Command::Quit);
    thread
        .join()
        .map_err(|_| anyhow::anyhow!("会话线程异常退出"))??;
    Ok(())
}
#[cfg(windows)]
fn main() {
    if let Err(e) = run() {
        eprintln!("NN远程: {e:#}");
        std::process::exit(1);
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("desk-client requires Windows 10/11.");
}
