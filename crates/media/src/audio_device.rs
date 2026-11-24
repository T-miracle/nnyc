//! Windows audio endpoints can vanish during a session. Keep each device clock
//! and error bus separate from RTC so reopening WASAPI preserves video and data.
use anyhow::{Context, Result};
use gst::prelude::*;
use serde_json::json;
use std::time::{Duration, Instant};

/// Choose the default speaker or an optionally named render endpoint for system capture.
pub enum Endpoint {
    Speaker,
    Loopback(Option<String>),
}
/// Reopen the WASAPI graph after a driver/device change while RTC continues.
pub struct AudioDevice {
    endpoint: Endpoint,
    device_graph: Option<gst::Pipeline>,
    next_attempt: Instant,
    unavailable: bool,
}
impl AudioDevice {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            device_graph: None,
            endpoint,
            next_attempt: Instant::now(),
            unavailable: false,
        }
    }
    /// A bounded, process-local PCM bridge keeps reset/retry independent of ICE and RTP.
    fn open(&self) -> Result<gst::Pipeline> {
        let graph = match self.endpoint {
            Endpoint::Speaker => {
                "interaudiosrc channel=desktop-speaker buffer-time=40000000 latency-time=20000000 period-time=10000000 \
                ! audio/x-raw,format=S16LE,channels=2,rate=48000 ! audioconvert ! audioresample ! wasapi2sink low-latency=true"
            }
            Endpoint::Loopback(_) => {
                "wasapi2src name=device loopback=true low-latency=true ! audioconvert ! audioresample \
                ! audio/x-raw,format=S16LE,channels=2,rate=48000 ! interaudiosink channel=desktop-loopback async=false sync=false"
            }
        };
        let pipeline = gst::parse::launch(graph)?
            .downcast::<gst::Pipeline>()
            .ok()
            .context("WASAPI device pipeline")?;
        if let Endpoint::Loopback(Some(id)) = &self.endpoint {
            pipeline
                .by_name("device")
                .context("WASAPI loopback source")?
                .set_property("device", id);
        }
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(e.into());
        }
        Ok(pipeline)
    }
    /// Poll on the session thread after decoded audio first arrives; failures retry at 2 s.
    pub fn poll(&mut self) {
        let mut failure = None;
        if let Some(output) = &self.device_graph {
            if let Some(bus) = output.bus() {
                for msg in bus.iter() {
                    match msg.view() {
                        gst::MessageView::Error(e) => {
                            failure = Some(e.error().to_string());
                            break;
                        }
                        gst::MessageView::StateChanged(s)
                            if msg.src() == Some(output.upcast_ref())
                                && s.current() == gst::State::Playing =>
                        {
                            self.unavailable = false;
                            crate::emit(json!({"type":"audio_state","state":"playing"}));
                        }
                        _ => {}
                    }
                }
            }
        } else if Instant::now() >= self.next_attempt {
            match self.open() {
                Ok(output) => self.device_graph = Some(output),
                Err(e) => failure = Some(e.to_string()),
            }
        }
        if let Some(e) = failure {
            if let Some(output) = self.device_graph.take() {
                let _ = output.set_state(gst::State::Null);
            }
            if !self.unavailable {
                crate::emit(json!({"type":"audio_state","state":"reconnecting","message":e}));
            }
            self.unavailable = true;
            self.next_attempt = Instant::now() + Duration::from_secs(2);
        }
    }
}
impl Drop for AudioDevice {
    fn drop(&mut self) {
        if let Some(output) = &self.device_graph {
            let _ = output.set_state(gst::State::Null);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn driver_error_schedules_audio_retry_without_propagating_it() {
        gst::init().unwrap();
        let graph = gst::Pipeline::new();
        graph.set_state(gst::State::Ready).unwrap();
        graph
            .bus()
            .unwrap()
            .post(gst::message::Error::new(
                gst::ResourceError::Write,
                "fixture output device reset",
            ))
            .unwrap();
        let mut device = AudioDevice::new(Endpoint::Speaker);
        device.device_graph = Some(graph.clone());
        device.poll();
        assert!(device.unavailable && device.device_graph.is_none());
        assert!(device.next_attempt > Instant::now());
        assert_eq!(graph.current_state(), gst::State::Null);
    }
}
