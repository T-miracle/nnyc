use anyhow::Result;
use clap::{Parser, Subcommand};
use desk_signal::{db::Store, ice::IceConfig, router};
use std::{
    io::{self, IsTerminal},
    net::SocketAddr,
    path::PathBuf,
};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(about = "Self-hosted WebRTC signaling and account administration")]
struct Cli {
    /// All admin commands must use the same persistent SQLite database as serve.
    #[arg(long, global = true, default_value = "desk.sqlite3")]
    db: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Snapshot a live database to a new file. The source must already exist.
    Backup { output: PathBuf },
    Serve {
        #[arg(long, default_value = "127.0.0.1:8787")]
        listen: SocketAddr,
    },
    #[command(subcommand)]
    User(User),
    #[command(subcommand)]
    Device(Device),
}

#[derive(Subcommand)]
enum User {
    /// Create an account. Enter the password at the prompt or via stdin.
    Add { username: String },
    /// Replace a password and revoke this user's account tokens and devices.
    Reset { username: String },
}

#[derive(Subcommand)]
enum Device {
    /// List bound device IDs for an account.
    List { username: String },
    /// Revoke an enrolled identity and disconnect it from the signal service.
    Revoke { username: String, device_id: String },
}

fn password() -> Result<Zeroizing<String>> {
    if io::stdin().is_terminal() {
        return Ok(Zeroizing::new(rpassword::prompt_password("Password: ")?));
    }
    let mut line = Zeroizing::new(String::new());
    io::stdin().read_line(&mut line)?;
    while line.ends_with(['\r', '\n']) {
        line.pop();
    }
    Ok(line)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(&cli.command, Command::Backup { .. }) {
        anyhow::ensure!(cli.db.is_file(), "source database does not exist");
    }
    let db = Store::open(&cli.db)?;
    match cli.command {
        Command::Backup { output } => db.backup(&output)?,
        Command::Serve { listen } => {
            let app = router(db, IceConfig::from_env()?)?;
            let listener = tokio::net::TcpListener::bind(listen).await?;
            println!("desk-signal listening on {}", listener.local_addr()?);
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        Command::User(User::Add { username }) => db.set_user(&username, &password()?, false)?,
        Command::User(User::Reset { username }) => db.set_user(&username, &password()?, true)?,
        Command::Device(Device::List { username }) => println!(
            "{}",
            serde_json::to_string_pretty(&db.admin_devices(&username)?)?
        ),
        Command::Device(Device::Revoke {
            username,
            device_id,
        }) => db.admin_revoke(&username, &device_id)?,
    }
    Ok(())
}
