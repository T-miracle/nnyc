use anyhow::{Context, Result};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::mpsc,
    time::Instant,
};

/// Loads the local media runtime. Capture, networking and role selection wait for session init.
pub struct PreparedWorker(Child);

impl PreparedWorker {
    pub fn spawn(preload_for_host: Option<bool>) -> Result<Self> {
        let exe = std::env::current_exe()?.with_file_name("desk-media.exe");
        let mut cmd = Command::new(&exe);
        cmd.arg("standby")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .creation_flags(0x08000000);
        if let Some(host) = preload_for_host {
            cmd.arg(if host { "warm-host" } else { "warm-viewer" });
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("无法启动 {}", exe.display()))?;
        Ok(Self(child))
    }

    pub fn into_running(mut self) -> Option<Self> {
        matches!(self.0.try_wait(), Ok(None)).then_some(self)
    }
}

pub struct Worker {
    commands: mpsc::UnboundedSender<Value>,
    pub events: mpsc::UnboundedReceiver<Value>,
}

fn record(bytes: &mut Vec<u8>, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *bytes, value)?;
    bytes.push(b'\n');
    Ok(())
}

/// Absolute positions supersede earlier positions, including during a resize drag.
/// Discrete events always flush their preceding location before reaching the wire.
#[derive(Default)]
struct PointerPacer {
    pending: Option<Value>,
    next_send: Option<Instant>,
}

impl PointerPacer {
    const INTERVAL: Duration = Duration::from_millis(8);

    fn flush(&mut self, bytes: &mut Vec<u8>, now: Instant) -> Result<()> {
        if let Some(point) = self.pending.take() {
            record(bytes, &point)?;
            self.next_send = Some(now + Self::INTERVAL);
        }
        Ok(())
    }
}

fn encode_batch(
    first: Value,
    rx: &mut mpsc::UnboundedReceiver<Value>,
    pointer: &mut PointerPacer,
    bytes: &mut Vec<u8>,
) -> Result<bool> {
    bytes.clear();
    let mut next = first;
    let mut close = false;
    for count in 1..=64 {
        if next["type"] == "data" && next["payload"]["op"] == "point" {
            pointer.pending = Some(next);
        } else {
            pointer.flush(bytes, Instant::now())?;
            close = next["type"] == "close";
            record(bytes, &next)?;
        }
        if close || bytes.len() >= 64 * 1024 || count == 64 {
            break;
        }
        let Ok(value) = rx.try_recv() else {
            break;
        };
        next = value;
    }
    let now = Instant::now();
    if pointer.next_send.is_none_or(|deadline| now >= deadline) {
        pointer.flush(bytes, now)?;
    }
    Ok(close)
}

async fn write_commands(
    input: &mut (impl AsyncWrite + Unpin),
    mut rx: mpsc::UnboundedReceiver<Value>,
) -> Result<()> {
    let mut pointer = PointerPacer::default();
    let mut bytes = Vec::new();
    loop {
        let incoming =
            if let Some(deadline) = pointer.next_send.filter(|_| pointer.pending.is_some()) {
                tokio::time::timeout_at(deadline, rx.recv()).await
            } else {
                Ok(rx.recv().await)
            };
        let close = match incoming {
            Ok(Some(command)) => encode_batch(command, &mut rx, &mut pointer, &mut bytes)?,
            idle => {
                bytes.clear();
                pointer.flush(&mut bytes, Instant::now())?;
                matches!(idle, Ok(None))
            }
        };
        if !bytes.is_empty() {
            input.write_all(&bytes).await?;
            input.flush().await?;
        }
        if close {
            break;
        }
    }
    Ok(())
}

impl Worker {
    #[cfg(test)]
    pub fn test_channel() -> (Self, mpsc::UnboundedReceiver<Value>) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (_, events) = mpsc::unbounded_channel();
        (Self { commands, events }, receiver)
    }

    pub fn start(prepared: PreparedWorker, host: bool, mut init: Value) -> Result<Self> {
        init["role"] = Value::from(if host { "host" } else { "viewer" });
        let mut child = prepared.0;
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (tx, rx) = mpsc::unbounded_channel::<Value>();
        let (events, notifications) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let writer = write_commands(&mut input, rx);
            let reader = async {
                while let Some(line) = lines.next_line().await? {
                    if line.len() > 2 * 1024 * 1024 {
                        anyhow::bail!("媒体消息超长");
                    }
                    let evt = serde_json::from_str::<Value>(&line)?;
                    if events.send(evt).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            let result: Result<()> = tokio::select! { r = writer => r, r = reader => r };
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

#[cfg(test)]
mod input_bench;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn batch(pointer: &mut PointerPacer, payloads: &[Value]) -> Vec<Value> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        for p in payloads {
            tx.send(json!({"type":"data","payload":p})).unwrap();
        }
        let mut bytes = Vec::new();
        let mut result = Vec::new();
        while let Ok(first) = rx.try_recv() {
            assert!(!encode_batch(first, &mut rx, pointer, &mut bytes).unwrap());
            result.extend(
                std::str::from_utf8(&bytes)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap()["payload"].clone()),
            );
        }
        result
    }

    #[test]
    fn absolute_drag_positions_flush_at_each_discrete_boundary_across_batches() {
        let p = |n| json!({"op":"point","x":n,"y":n});
        let button = |name, down| json!({"op":"button","button":name,"down":down});
        // Freeze the next periodic send while checking ordering at explicit barriers.
        let mut pointer = PointerPacer {
            pending: None,
            next_send: Some(Instant::now() + Duration::from_secs(60)),
        };
        let down = button("left", true);
        assert!(batch(&mut pointer, &[p(1), p(2)]).is_empty());
        assert_eq!(batch(&mut pointer, &[down.clone()]), [p(2), down]);
        let mut positions: Vec<_> = (3..=138).map(p).collect();
        positions.push(button("right", true));
        positions.push(button("left", false));
        let emitted = batch(&mut pointer, &positions);
        assert!(emitted.ends_with(&[p(138), button("right", true), button("left", false)]));
        for barrier in [
            json!({"op":"key"}),
            json!({"op":"wheel"}),
            json!({"op":"file"}),
            json!({"op":"release"}),
        ] {
            assert_eq!(
                batch(&mut pointer, &[p(7), p(8), barrier.clone()]),
                [p(8), barrier]
            );
        }
    }

    #[tokio::test]
    async fn isolated_pointer_is_immediate_and_the_trailing_position_has_a_deadline() {
        let (tx, rx) = mpsc::unbounded_channel();
        let (mut writer, reader) = tokio::io::duplex(2048);
        let task = tokio::spawn(async move { write_commands(&mut writer, rx).await.unwrap() });
        let mut lines = BufReader::new(reader).lines();
        for x in [0., 0.8] {
            let p = json!({"type":"data","payload":{"op":"point","x":x,"y":0.5}});
            tx.send(p.clone()).unwrap();
            let line = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), p);
        }
        drop(tx);
        task.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resize_drag_does_not_queue_every_position_before_button_up() {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::{Duration, Instant},
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        let writing = tokio::spawn(async move { write_commands(&mut writer, rx).await.unwrap() });
        let consumed = Arc::new(AtomicUsize::new(0));
        let count = consumed.clone();
        let reading = tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            let mut last = None;
            let mut held = false;
            while let Some(line) = lines.next_line().await.unwrap() {
                let command: Value = serde_json::from_str(&line).unwrap();
                let payload = &command["payload"];
                match payload["op"].as_str() {
                    Some("point") => {
                        assert!(held);
                        last = payload["x"].as_f64();
                        count.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(4)).await;
                    }
                    Some("button") if payload["down"] == true => held = true,
                    Some("button") => {
                        assert!(held);
                        return (Instant::now(), last);
                    }
                    _ => panic!("unexpected drag fixture record"),
                }
            }
            panic!("button-up missing")
        });
        let send = |p| tx.send(json!({"type":"data","payload":p})).unwrap();
        send(json!({"op":"button","button":"left","down":true}));
        let start = Instant::now();
        let mut tick = tokio::time::interval(Duration::from_millis(1));
        for id in 1..=128 {
            tick.tick().await;
            send(json!({"op":"point","x":f64::from(id)/128., "y":0.5}));
        }
        let released = Instant::now();
        let before_up = consumed.load(Ordering::Relaxed);
        send(json!({"op":"button","button":"left","down":false}));
        drop(tx);
        writing.await.unwrap();
        let (seen, last) = reading.await.unwrap();
        let delivered = consumed.load(Ordering::Relaxed);
        eprintln!(
            "128 positions at 1 kHz, 4 ms simulated resize handler: {delivered} delivered, {} pending at release, {:.2} ms until up",
            delivered - before_up,
            seen.duration_since(released).as_secs_f64() * 1000.
        );
        assert_eq!(last, Some(1.));
        assert!(
            delivered
                <= 3 + (released.duration_since(start).as_millis()
                    / PointerPacer::INTERVAL.as_millis()) as usize
        );
    }
}
