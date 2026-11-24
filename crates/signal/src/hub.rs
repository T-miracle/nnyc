//! Session decisions and both busy flags change together under the hub lock.
use crate::{
    db::{Device, Kind},
    ice::IceConfig,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Connect { host_id: String },
    Accept { session_id: String },
    Reject { session_id: String },
    Signal { session_id: String, data: Value },
    End { session_id: String },
    Interrupt { session_id: String },
    Ice { session_id: String },
}

/// The socket UUID distinguishes cleanup of a disconnected connection from its replacement.
pub struct Peer {
    pub device: Device,
    pub socket: Uuid,
    pub send: mpsc::Sender<Value>,
    pub stop: watch::Sender<Option<Value>>,
    pub session: Option<String>,
}

struct Session {
    client: String,
    host: String,
    created: Instant,
    accepted: bool,
}

#[derive(Default)]
pub struct Hub {
    pub peers: HashMap<String, Peer>,
    sessions: HashMap<String, Session>,
}

impl Hub {
    pub fn emit(&self, device: &str, event: Value) {
        if let Some(p) = self.peers.get(device)
            && p.send.try_send(event).is_err()
        {
            // Dropping an SDP or an end event would leave the clients with inconsistent state.
            p.stop.send_replace(Some(Value::Null));
        }
    }

    /// Resolve the other endpoint from trusted session state for a fresh enrollment check.
    pub fn other_device<'a>(&'a self, from: &str, command: &'a Command) -> Option<&'a str> {
        if let Command::Connect { host_id } = command {
            return Some(host_id);
        }
        let session = self.sessions.get(self.peers.get(from)?.session.as_ref()?)?;
        Some(if session.host == from {
            &session.client
        } else {
            &session.host
        })
    }

    pub fn command(
        &mut self,
        from: &str,
        command: Command,
        ice: &IceConfig,
    ) -> Result<(), &'static str> {
        if let Command::Connect { host_id } = command {
            return self.connect(from, &host_id);
        }
        let id = match &command {
            Command::Accept { session_id }
            | Command::Reject { session_id }
            | Command::Signal { session_id, .. }
            | Command::End { session_id }
            | Command::Interrupt { session_id }
            | Command::Ice { session_id } => session_id,
            Command::Connect { .. } => unreachable!(),
        };
        // Peers can only operate on the one session attached to their proven device.
        if self.peers.get(from).and_then(|p| p.session.as_ref()) != Some(id) {
            return Err("unknown_session");
        }
        let session = self.sessions.get_mut(id).ok_or("unknown_session")?;
        let is_host = session.host == from;
        match &command {
            Command::Accept { .. } | Command::Reject { .. } if !is_host || session.accepted => {
                Err("not_pending_host")
            }
            Command::Accept { .. } => {
                session.accepted = true;
                let peers = [session.client.clone(), session.host.clone()];
                for peer in peers {
                    self.emit(&peer, json!({"type":"accepted","session_id":id,"ice_servers":ice.servers(&peer,id)}));
                }
                Ok(())
            }
            Command::Reject { .. } => {
                self.end(id, "rejected");
                Ok(())
            }
            Command::End { .. } => {
                self.end(id, "ended");
                Ok(())
            }
            Command::Signal { .. } | Command::Ice { .. } | Command::Interrupt { .. }
                if !session.accepted =>
            {
                Err("not_accepted")
            }
            Command::Interrupt { .. } => {
                self.end(id, "disconnected");
                Ok(())
            }
            Command::Ice { .. } => {
                self.emit(
                    from,
                    json!({"type":"ice","session_id":id,"ice_servers":ice.servers(from,id)}),
                );
                Ok(())
            }
            Command::Signal { data, .. } => {
                let valid = match data.get("type").and_then(Value::as_str) {
                    Some("offer") if is_host => valid_sdp(data),
                    Some("answer") if !is_host => valid_sdp(data),
                    Some("candidate") => data
                        .get("candidate")
                        .and_then(|v| v.get("candidate"))
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.len() <= 4096),
                    _ => false,
                };
                if !valid {
                    return Err("invalid_signal");
                }
                let other = if is_host {
                    session.client.clone()
                } else {
                    session.host.clone()
                };
                self.emit(&other, json!({"type":"signal","session_id":id,"data":data}));
                Ok(())
            }
            Command::Connect { .. } => unreachable!(),
        }
    }

    fn connect(&mut self, from: &str, host: &str) -> Result<(), &'static str> {
        let client = self.peers.get(from).ok_or("unavailable")?;
        let target = self.peers.get(host).ok_or("unavailable")?;
        if from == host
            || target.device.owner != client.device.owner
            || target.device.kind == Kind::Client
            || client.device.kind == Kind::Host
        {
            return Err("unavailable");
        }
        if client.session.is_some() || target.session.is_some() {
            return Err("busy");
        }
        let name = client.device.name.clone();
        let id = Uuid::new_v4().to_string();
        self.sessions.insert(
            id.clone(),
            Session {
                client: from.into(),
                host: host.into(),
                created: Instant::now(),
                accepted: false,
            },
        );
        for peer in [from, host] {
            self.peers.get_mut(peer).unwrap().session = Some(id.clone());
        }
        self.emit(from, json!({"type":"pending","session_id":id}));
        self.emit(
            host,
            json!({"type":"request","session_id":id,"peer_id":from,"peer_name":name}),
        );
        Ok(())
    }

    fn end(&mut self, id: &str, reason: &str) {
        if let Some(session) = self.sessions.remove(id) {
            for device in [session.client, session.host] {
                if let Some(p) = self.peers.get_mut(&device) {
                    p.session = None;
                }
                self.emit(
                    &device,
                    json!({"type":"ended","session_id":id,"reason":reason}),
                );
            }
        }
    }

    pub fn remove(&mut self, device: &str, socket: Option<Uuid>, reason: &str) {
        if let Some(p) = self.peers.get(device)
            && socket.is_none_or(|id| p.socket == id)
        {
            let p = self.peers.remove(device).unwrap();
            let notification = p.session.as_ref().map_or(
                Value::Null,
                |id| json!({"type":"ended","session_id":id,"reason":reason}),
            );
            p.stop.send_replace(Some(notification));
            if let Some(id) = p.session {
                self.end(&id, reason);
            }
        }
    }

    pub fn expire(&mut self, device: &str) {
        let pending = self
            .peers
            .get(device)
            .and_then(|p| p.session.clone())
            .filter(|id| {
                self.sessions
                    .get(id)
                    .is_some_and(|s| !s.accepted && s.created.elapsed() >= Duration::from_secs(30))
            });
        if let Some(id) = pending {
            self.end(&id, "timeout");
        }
    }
}

fn valid_sdp(data: &Value) -> bool {
    data.get("sdp")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && s.len() <= 120_000)
}
