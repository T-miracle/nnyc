//! Opt-in, local pipe benchmark. No desktop injection, media process, or network service is started.
use super::{PointerPacer, encode_batch};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write, pipe},
    sync::mpsc::sync_channel,
    time::Instant,
};
use tokio::sync::mpsc;

fn summarize(mut elapsed: Vec<f64>) -> Value {
    elapsed.sort_by(f64::total_cmp);
    json!({"samples":elapsed.len(), "median_ms":elapsed[elapsed.len()/2],
        "p95_ms":elapsed[(elapsed.len()*95).div_ceil(100)-1]})
}

#[test]
#[ignore = "times local IPC using an anonymous pipe with an isolated reader"]
fn measure_input_pipe_under_backlog() -> Result<()> {
    let (read, mut write) = pipe()?;
    let (ack, received) = sync_channel(1);
    let reader = std::thread::spawn(move || -> Result<()> {
        let mut sent = 0;
        let mut position = None;
        for line in BufReader::new(read).lines() {
            let cmd: Value = serde_json::from_str(&line?)?;
            let payload = &cmd["payload"];
            if payload["op"] == "point" {
                sent += 1;
                position = payload["x"].as_f64();
            } else if payload["op"] == "key" {
                ack.send((sent, position.take()))?;
                sent = 0;
            }
        }
        Ok(())
    });
    let mut conditions = Vec::new();
    let mut bytes = Vec::new();
    for count in [0, 32, 256] {
        let mut before = Vec::new();
        let mut after = Vec::new();
        for run in 0..128 {
            for optimized in [run % 2 == 0, run % 2 != 0] {
                let (tx, mut rx) = mpsc::unbounded_channel();
                for i in 0..count {
                    let fraction = f64::from(i + 1) / f64::from(count);
                    tx.send(
                        json!({"type":"data","payload":{"op":"point","x":fraction,"y":fraction}}),
                    )?;
                }
                tx.send(json!({"type":"data","payload":{"op":"key","vk":65,"down":true}}))?;
                let start = Instant::now();
                let mut pointer = PointerPacer::default();
                while let Ok(first) = rx.try_recv() {
                    if optimized {
                        encode_batch(first, &mut rx, &mut pointer, &mut bytes)?;
                        write.write_all(&bytes)?;
                    } else {
                        // Original production writer issued an entire pipe write for each record.
                        let mut wire = serde_json::to_vec(&first)?;
                        wire.push(b'\n');
                        write.write_all(&wire)?;
                    }
                    write.flush()?;
                }
                let (sent, last) = received.recv()?;
                let ms = start.elapsed().as_secs_f64() * 1000.;
                assert_eq!(last, (count > 0).then_some(1.0));
                if optimized {
                    assert!(sent <= (count + 63) / 64);
                    after.push(ms);
                } else {
                    assert_eq!(sent, count);
                    before.push(ms);
                }
            }
        }
        conditions.push(
            json!({"pending_positions":count,"before":summarize(before),"after":summarize(after)}),
        );
    }
    drop(write);
    reader.join().expect("pipe reader panicked")?;
    println!(
        "{}",
        json!({"endpoint":"prefilled client media queue to parsed key in anonymous pipe reader",
        "conditions":conditions})
    );
    Ok(())
}
