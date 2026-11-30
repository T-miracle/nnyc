//! One-shot session events based on completed video-sink renders.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[derive(Default)]
pub struct Presentation {
    first_reported: bool,
    challenge: Option<(String, u64, Option<u64>)>,
}

impl Presentation {
    /// Untagged challenges need a new render. A unique display epoch can also
    /// identify a target frame already on screen when the control message arrives.
    pub fn arm(&mut self, command: &Value, count: u64) -> Result<()> {
        let nonce = command["nonce"]
            .as_str()
            .context("Missing frame challenge")?;
        ensure!(
            !nonce.is_empty() && nonce.len() <= 128,
            "Invalid frame challenge"
        );
        let epoch = command.get("epoch").filter(|v| !v.is_null()).map(|v| v.as_u64().filter(|n| *n > 0).context("Invalid display epoch")).transpose()?;
        self.challenge = Some((nonce.to_owned(), count, epoch));
        Ok(())
    }

    pub fn poll(&mut self, count: u64, displayed_epoch: u64, size: (i32, i32)) {
        if self.first_reported && self.challenge.is_none() {
            return;
        }
        if !self.first_reported && count > 0 {
            self.first_reported = true;
            crate::emit(json!({"type":"first_frame","frames":count}));
        }
        if self
            .challenge
            .as_ref()
            .is_some_and(|(_, previous, epoch)| match epoch {
                Some(target) => count > 0 && *target == displayed_epoch,
                None => count > *previous,
            })
        {
            let (nonce, _, _) = self.challenge.take().unwrap();
            crate::emit(json!({"type":"frame_presented","nonce":nonce,"epoch":displayed_epoch,"width":size.0,"height":size.1}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_frames_from_the_previous_display_cannot_unlock_input() -> Result<()> {
        let mut p = Presentation::default();
        p.arm(&json!({"nonce":"switch","epoch":3}), 10)?;
        p.poll(15, 0, (640, 480));
        p.poll(18, 2, (640, 480));
        assert!(p.challenge.is_some());
        p.poll(19, 3, (640, 480));
        assert!(p.challenge.is_none());
        Ok(())
    }
}
