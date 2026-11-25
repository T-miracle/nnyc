use anyhow::{Context, Result};
use serde_json::Value;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::mpsc,
};

pub struct Worker {
    commands: mpsc::UnboundedSender<Value>,
    pub events: mpsc::UnboundedReceiver<Value>,
}
impl Worker {
    #[cfg(test)]
    pub fn test_channel() -> (Self, mpsc::UnboundedReceiver<Value>) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (_, events) = mpsc::unbounded_channel();
        (Self { commands, events }, receiver)
    }
    pub fn start(host: bool, init: Value) -> Result<Self> {
        let exe = std::env::current_exe()?.with_file_name("desk-media.exe");
        let mut cmd = Command::new(&exe);
        cmd.arg(if host { "host" } else { "viewer" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .creation_flags(0x08000000);
        // Prefer private, installed runtime to process-wide PATH changes.
        let base = exe.parent().unwrap();
        for root in [base.join("gstreamer"), base.join("runtime")] {
            let bin = root.join("bin");
            if bin.is_dir() {
                let mut path = vec![bin];
                path.extend(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default(),
                ));
                cmd.env("PATH", std::env::join_paths(path)?);
                cmd.env("GST_PLUGIN_SYSTEM_PATH_1_0", root.join("lib/gstreamer-1.0"));
                let scanner = root.join("libexec/gstreamer-1.0/gst-plugin-scanner.exe");
                if scanner.is_file() {
                    cmd.env("GST_PLUGIN_SCANNER_1_0", scanner);
                }
                break;
            }
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("无法启动 {}", exe.display()))?;
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let (events, notifications) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let result:Result<()> = async {
                loop {tokio::select!{
                    v=rx.recv()=>{let Some(v)=v else {break};
                        let mut b=serde_json::to_vec(&v)?; b.push(10); input.write_all(&b).await?; input.flush().await?;
                        if v["type"]=="close" {break;}
                    }
                    v=lines.next_line()=>{let Some(line)=v? else{break};
                        if line.len()>2*1024*1024{anyhow::bail!("媒体消息超长")}
                        let evt=serde_json::from_str::<Value>(&line)?;
                        if events.send(evt).is_err(){break;}
                    }
                }}
                Ok(())
            }.await;
            drop(input);
            if tokio::time::timeout(std::time::Duration::from_secs(2), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
            let _=events.send(serde_json::json!({"type":"worker_exit","message":result.err().map(|e|e.to_string()).unwrap_or_default()}));
        });
        let w = Self {
            commands: tx,
            events: notifications,
        };
        w.send(init)?;
        Ok(w)
    }
    pub fn send(&self, v: Value) -> Result<()> {
        self.commands
            .send(v)
            .map_err(|_| anyhow::anyhow!("媒体进程已退出"))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.send(serde_json::json!({"type":"close"}));
    }
}
