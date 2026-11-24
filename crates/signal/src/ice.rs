//! ICE configuration is an operator setting. Each approved endpoint gets its own TURN username.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha1::Sha1;
use std::{
    env, fs,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Default)]
pub struct IceConfig {
    stun: Vec<String>,
    turn: Vec<String>,
    secret: String,
}

impl IceConfig {
    pub fn from_env() -> Result<Self> {
        let urls = |name: &str| {
            env::var(name)
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let secret = match env::var("DESK_TURN_SECRET_FILE") {
            Ok(path) => fs::read_to_string(path)?
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
            Err(_) => env::var("DESK_TURN_SECRET").unwrap_or_default(),
        };
        Self::new(urls("DESK_STUN_URLS"), urls("DESK_TURN_URLS"), secret)
    }

    pub fn new(stun: Vec<String>, turn: Vec<String>, secret: String) -> Result<Self> {
        ensure!(
            stun.len() <= 1,
            "the desktop media runtime accepts one STUN server"
        );
        for (urls, schemes) in [(&stun, &["stun:"][..]), (&turn, &["turn:", "turns:"][..])] {
            ensure!(
                urls.len() <= 16
                    && urls.iter().all(|u| u.len() <= 512
                        && !u.chars().any(char::is_whitespace)
                        && schemes
                            .iter()
                            .any(|s| u.starts_with(s) && u.len() > s.len())),
                "invalid ICE server URL"
            );
        }
        ensure!(
            turn.is_empty() || secret.len() >= 32,
            "DESK_TURN_SECRET must be at least 32 bytes with TURN enabled"
        );
        Ok(Self { stun, turn, secret })
    }

    /// Return browser RTCIceServer dictionaries, with coturn REST credentials valid for one hour.
    pub fn servers(&self, device: &str, session: &str) -> Vec<Value> {
        let mut servers = Vec::new();
        if !self.stun.is_empty() {
            servers.push(json!({"urls":self.stun}));
        }
        if !self.turn.is_empty() {
            let expiry = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                + 3600;
            let username = format!("{expiry}:{session}-{device}");
            let mut mac = Hmac::<Sha1>::new_from_slice(self.secret.as_bytes())
                .expect("HMAC accepts arbitrary key lengths");
            mac.update(username.as_bytes());
            servers.push(json!({"urls":self.turn,"username":username,"credential":STANDARD.encode(mac.finalize().into_bytes())}));
        }
        servers
    }
}
