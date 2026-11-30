use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub const CHUNK: usize = 12 * 1024;

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Wire {
    Offer {
        id: Uuid,
        name: String,
        size: u64,
    },
    Ack {
        id: Uuid,
        offset: u64,
    },
    Chunk {
        id: Uuid,
        offset: u64,
        bytes: String,
    },
    Finish {
        id: Uuid,
        sha256: String,
    },
    Done {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
}
impl Wire {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Offer { id, .. }
            | Self::Ack { id, .. }
            | Self::Chunk { id, .. }
            | Self::Finish { id, .. }
            | Self::Done { id }
            | Self::Cancel { id } => *id,
        }
    }
}

struct Stream<F> {
    id: Uuid,
    name: String,
    size: u64,
    offset: u64,
    file: F,
    hash: Sha256,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FileProgress {
    pub sending: bool,
    pub name: String,
    pub bytes: u64,
    pub total: u64,
}

impl<F> Stream<F> {
    fn progress(&self, sending: bool) -> FileProgress {
        FileProgress {
            sending,
            name: self.name.clone(),
            bytes: self.offset,
            total: self.size,
        }
    }
}

pub struct Files {
    inbox: PathBuf,
    sending: Option<Stream<File>>,
    receiving: Option<Stream<NamedTempFile>>,
    pub status: String,
    finish_sent: bool,
    pending: VecDeque<PathBuf>,
    pub completed: VecDeque<String>,
}

fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 220
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !(["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                n.len() <= 2 && n.chars().count() == 1 && "0123456789¹²³".contains(n)
            })
        }))
}

impl Files {
    /// The profile lock is already held. Only reap files created in our private staging directory.
    pub fn clean_staging(inbox: &Path) -> Result<()> {
        let stage = inbox.join(".deskstream-staging");
        if !stage.try_exists()? {
            return Ok(());
        }
        let metadata = fs::symlink_metadata(&stage)?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "无效的接收暂存目录"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                metadata.file_attributes() & 0x400 == 0,
                "暂存目录不能是重解析点"
            );
        }
        for entry in fs::read_dir(stage)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".desk-") && name.ends_with(".part") && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
    pub fn new(inbox: PathBuf) -> Self {
        Self {
            inbox,
            sending: None,
            receiving: None,
            status: String::new(),
            finish_sent: false,
            pending: Default::default(),
            completed: Default::default(),
        }
    }
    pub fn progress(&self) -> Vec<FileProgress> {
        self.sending
            .iter()
            .map(|s| s.progress(true))
            .chain(self.receiving.iter().map(|s| s.progress(false)))
            .collect()
    }
    pub fn pending_names(&self) -> Vec<String> {
        self.pending
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect()
    }
    fn record_done(&mut self) {
        self.completed.push_front(self.status.clone());
        self.completed.truncate(12);
    }
    /// A batch shares the current authorized connection. Open each source only when its turn starts.
    pub fn enqueue(&mut self, paths: Vec<PathBuf>) -> Result<Option<Wire>> {
        ensure!(
            !paths.is_empty() && paths.len() + self.pending.len() <= 128,
            "单次队列最多 128 个文件"
        );
        for path in &paths {
            ensure!(
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(safe_name),
                "请拖入可在 Windows 接收的普通文件"
            );
        }
        self.pending.extend(paths);
        self.start_next()
    }
    fn start_next(&mut self) -> Result<Option<Wire>> {
        if self.sending.is_some() {
            return Ok(None);
        }
        let Some(path) = self.pending.pop_front() else {
            return Ok(None);
        };
        match self.offer(&path) {
            Ok(offer) => Ok(Some(offer)),
            Err(error) => {
                self.pending.clear();
                self.status = format!("发送队列已停止：{error}");
                Err(error)
            }
        }
    }
    /// Stop-and-wait puts at most one file chunk in the control connection's queue.
    pub fn offer(&mut self, path: &Path) -> Result<Wire> {
        ensure!(self.sending.is_none(), "已有文件正在发送");
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .context("无效文件名")?
            .to_owned();
        ensure!(safe_name(&name), "此文件名无法在 Windows 接收");
        let file = File::open(path)?;
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "请选择一个普通文件");
        let id = Uuid::new_v4();
        let size = meta.len();
        self.sending = Some(Stream {
            id,
            name: name.clone(),
            size,
            offset: 0,
            file,
            hash: Sha256::new(),
        });
        self.finish_sent = false;
        self.status = format!("正在发送 {name}");
        Ok(Wire::Offer { id, name, size })
    }
    pub fn cancel(&mut self, id: Uuid) {
        if self.sending.as_ref().is_some_and(|s| s.id == id) {
            self.sending = None;
            self.pending.clear();
        }
        if self.receiving.as_ref().is_some_and(|s| s.id == id) {
            self.receiving = None;
        }
    }
    pub fn cancel_all(&mut self) -> Vec<Wire> {
        self.pending.clear();
        self.sending
            .take()
            .map(|s| s.id)
            .into_iter()
            .chain(self.receiving.take().map(|s| s.id))
            .map(|id| Wire::Cancel { id })
            .collect()
    }
    pub fn handle(&mut self, msg: Wire) -> Result<Option<Wire>> {
        let id = msg.id();
        match msg {
            Wire::Offer { name, size, .. } => {
                ensure!(
                    self.receiving.is_none() && !self.sending.as_ref().is_some_and(|s| s.id == id),
                    "接收端正忙"
                );
                ensure!(safe_name(&name), "无效文件名");
                let stage = self.inbox.join(".deskstream-staging");
                fs::create_dir_all(&stage)?;
                Self::clean_staging(&self.inbox)?;
                let file = tempfile::Builder::new()
                    .prefix(".desk-")
                    .suffix(".part")
                    .tempfile_in(stage)?;
                self.receiving = Some(Stream {
                    id,
                    name,
                    size,
                    offset: 0,
                    file,
                    hash: Sha256::new(),
                });
                Ok(Some(Wire::Ack { id, offset: 0 }))
            }
            Wire::Ack { offset, .. } => {
                let s = self
                    .sending
                    .as_mut()
                    .filter(|s| s.id == id)
                    .context("未知发送任务")?;
                ensure!(s.offset == offset && !self.finish_sent, "文件确认位置无效");
                if offset == s.size {
                    self.finish_sent = true;
                    return Ok(Some(Wire::Finish {
                        id,
                        sha256: format!("{:x}", s.hash.clone().finalize()),
                    }));
                }
                let mut buffer = vec![0; (s.size - offset).min(CHUNK as u64) as usize];
                s.file
                    .read_exact(&mut buffer)
                    .context("源文件在传输中被修改")?;
                s.hash.update(&buffer);
                s.offset += buffer.len() as u64;
                self.status = format!(
                    "发送 {} · {} / {} KiB",
                    s.name,
                    s.offset / 1024,
                    s.size / 1024
                );
                Ok(Some(Wire::Chunk {
                    id,
                    offset,
                    bytes: STANDARD.encode(buffer),
                }))
            }
            Wire::Chunk { offset, bytes, .. } => {
                let s = self
                    .receiving
                    .as_mut()
                    .filter(|s| s.id == id)
                    .context("未知接收任务")?;
                ensure!(
                    s.offset == offset && bytes.len() <= CHUNK.div_ceil(3) * 4,
                    "文件块无效"
                );
                let data = STANDARD.decode(bytes)?;
                ensure!(
                    !data.is_empty() && data.len() as u64 <= s.size - s.offset,
                    "文件长度无效"
                );
                s.file.write_all(&data)?;
                s.hash.update(&data);
                s.offset += data.len() as u64;
                self.status = format!(
                    "接收 {} · {} / {} KiB",
                    s.name,
                    s.offset / 1024,
                    s.size / 1024
                );
                Ok(Some(Wire::Ack {
                    id,
                    offset: s.offset,
                }))
            }
            Wire::Finish { sha256, .. } => {
                ensure!(
                    self.receiving.as_ref().is_some_and(|s| s.id == id),
                    "未知接收任务"
                );
                let s = self.receiving.take().unwrap();
                ensure!(
                    s.size == s.offset && format!("{:x}", s.hash.finalize()) == sha256,
                    "接收文件校验失败"
                );
                s.file.as_file().sync_all()?;
                let stem = Path::new(&s.name)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                let ext = Path::new(&s.name)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_default();
                let mut temp = s.file;
                for n in 0..10000 {
                    let name = if n == 0 {
                        s.name.clone()
                    } else {
                        format!("{stem} ({n}){ext}")
                    };
                    match temp.persist_noclobber(self.inbox.join(&name)) {
                        Ok(_) => {
                            self.status = format!("已接收 {name}");
                            self.record_done();
                            return Ok(Some(Wire::Done { id }));
                        }
                        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                            temp = e.file
                        }
                        Err(e) => return Err(e.error.into()),
                    }
                }
                bail!("接收目录有过多重名文件")
            }
            Wire::Done { .. } => {
                ensure!(
                    self.finish_sent && self.sending.as_ref().is_some_and(|s| s.id == id),
                    "未知完成通知"
                );
                self.status = format!("已发送 {}", self.sending.take().unwrap().name);
                self.record_done();
                self.start_next()
            }
            Wire::Cancel { .. } => {
                self.cancel(id);
                self.status = "传输已取消".into();
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn invalid_batch_and_cancellation_leave_no_files_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first.bin");
        let second = tmp.path().join("second.bin");
        for path in [&first, &second] {
            fs::write(path, b"batch").unwrap();
        }
        let mut files = Files::new(tmp.path().join("inbox"));
        assert!(
            files
                .enqueue(vec![first.clone(), tmp.path().to_owned()])
                .is_err()
        );
        assert!(files.progress().is_empty() && files.pending_names().is_empty());
        let offer = files
            .enqueue(vec![first.clone(), second.clone()])
            .unwrap()
            .unwrap();
        assert_eq!(files.pending_names(), ["second.bin"]);
        files.handle(Wire::Cancel { id: offer.id() }).unwrap();
        assert!(files.progress().is_empty() && files.pending_names().is_empty());
        let next = files.enqueue(vec![second, first]).unwrap().unwrap();
        assert_eq!(files.cancel_all()[0].id(), next.id());
        assert!(files.progress().is_empty() && files.pending_names().is_empty());
        assert!(files.completed.is_empty());
    }
}
