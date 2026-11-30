//! Local authenticated IPC for the installed Windows console component.
//! The existing remote session owns authorization, epochs and presentation receipts.
mod capture;
mod pipe;
mod server;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use server::run;
pub fn physical_session() -> Result<u32> { server::current_session() }

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Key { symbol: u32 },
    Click { x: u16, y: u16 },
}
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConsoleInput")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Geometry {
    pub id: Uuid,
    pub canvas: [u32; 2],
    pub monitor: [u32; 4],
}

/// Pixels and input are deliberately absent from Debug and persisted diagnostics.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status,
    Frame { device: String, #[serde(default)] incremental: bool },
    Input { layout: Uuid, input: Input },
}

#[derive(Serialize, Deserialize)]
struct Response {
    ok: bool,
    message: String,
    geometry: Option<Geometry>,
    jpeg: Option<String>,
    #[serde(default)]
    patch: Option<Patch>,
}
impl Response {
    fn success() -> Self {
        Self {
            ok: true,
            message: String::new(),
            geometry: None,
            jpeg: None,
            patch: None,
        }
    }
}

/// An RGB PNG rectangle relative to the preceding acknowledged full-size picture.
#[derive(Serialize, Deserialize)]
pub struct Patch {
    pub x: u32,
    pub y: u32,
    pub png: String,
}

pub struct Frame {
    pub geometry: Geometry,
    pub jpeg: Option<String>,
    pub patch: Option<Patch>,
}

/// One local connection, used exclusively by a background thread of desk-client.
pub struct Client(pipe::Pipe);
/// Change unattended enrollment only through the authenticated installed helper.
pub fn configure_host(profile: &std::path::Path, value: Option<crate::host_enrollment::Enrollment>) -> Result<()> {
    let session = server::current_session()?;
    let pipe = pipe::Pipe::connect(&format!(r"\\.\pipe\DeskStreamEnrollment-v1-{session}"))?;
    server::verify_server(pipe.raw(), session)?;
    pipe.send(&(profile, value))?;
    let response: Response = pipe.receive()?;
    ensure!(response.ok, "{}", response.message);
    Ok(())
}
impl Client {
    pub fn connect() -> Result<Self> {
        let session = server::current_session()?;
        let connection = pipe::Pipe::connect(&pipe::name(session))?;
        server::verify_server(connection.raw(), session)?;
        let mut client = Self(connection);
        client.call(&Request::Status)?;
        Ok(client)
    }

    fn call(&mut self, request: &Request) -> Result<Response> {
        self.0.send(request)?;
        let response: Response = self.0.receive()?;
        ensure!(response.ok, "{}", response.message);
        Ok(response)
    }

    pub fn frame(&mut self, device: &str, incremental: bool) -> Result<Option<Frame>> {
        let response = self.call(&Request::Frame {
            device: device.into(),
            incremental,
        })?;
        match response.geometry {
            Some(geometry) => {
                ensure!(response.jpeg.is_some() != response.patch.is_some(), "登录屏更新类型无效");
                Ok(Some(Frame { jpeg: response.jpeg, patch: response.patch, geometry }))
            }
            None => Ok(None),
        }
    }

    pub fn input(&mut self, layout: Uuid, input: Input) -> Result<()> {
        self.call(&Request::Input { layout, input })?;
        Ok(())
    }
}
