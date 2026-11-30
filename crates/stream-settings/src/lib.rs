use serde::{Deserialize, Serialize};

/// Stable wire order for standard Windows pointers that can be drawn by the viewer.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum CursorShape {
    Arrow = 1,
    IBeam,
    Wait,
    Cross,
    UpArrow,
    SizeNwSe,
    SizeNeSw,
    SizeWe,
    SizeNs,
    SizeAll,
    No,
    Hand,
    AppStarting,
    Help,
}

impl CursorShape {
    pub const ALL: [Self; 14] = [
        Self::Arrow, Self::IBeam, Self::Wait, Self::Cross, Self::UpArrow, Self::SizeNwSe,
        Self::SizeNeSw, Self::SizeWe, Self::SizeNs, Self::SizeAll, Self::No, Self::Hand,
        Self::AppStarting, Self::Help,
    ];
    pub fn from_code(code: u8) -> Option<Self> {
        code.checked_sub(1).and_then(|index| Self::ALL.get(usize::from(index)).copied())
    }
}

pub const MAX_FPS: u32 = 240;
pub const FRAME_RATES: [u32; 7] = [30, 60, 90, 120, 144, 165, MAX_FPS];
pub const DEFAULT_FPS: u32 = 60;
pub const DEFAULT_KBPS: u32 = 30_000;
pub const MIN_CUSTOM_MBPS: u32 = 1;
pub const MAX_CUSTOM_MBPS: u32 = 500;
pub const MAX_KBPS: u32 = MAX_CUSTOM_MBPS * 1000;

/// Windows display modes can truncate fractional broadcast rates (e.g. 59.94 Hz).
pub fn nominal_hz(hz: u32) -> u32 {
    match hz {
        29 | 59 | 89 | 119 | 143 | 164 | 239 => hz + 1,
        0 | 1 => DEFAULT_FPS,
        _ => hz,
    }
}

/// Select a supported preset, retaining a sub-30 Hz output's physical limit.
pub fn selected_fps(preference: Option<u32>, maximum: u32) -> u32 {
    let limit = preference
        .unwrap_or(DEFAULT_FPS)
        .max(FRAME_RATES[0])
        .min(maximum);
    FRAME_RATES
        .into_iter()
        .rev()
        .find(|&fps| fps <= limit)
        .unwrap_or(limit)
}

/// Per-device preferences; a missing bitrate in an older profile means 30 Mbps.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VideoLimits {
    pub max_fps: Option<u32>,
    pub max_kbps: Option<u32>,
}

impl Default for VideoLimits {
    fn default() -> Self {
        Self { max_fps: None, max_kbps: Some(DEFAULT_KBPS) }
    }
}

impl VideoLimits {
    pub fn bitrate_kbps(self) -> u32 {
        self.max_kbps.unwrap_or(DEFAULT_KBPS)
    }

    pub fn validate(self) -> Result<Self, &'static str> {
        if self.max_fps.is_some_and(|fps| !(1..=MAX_FPS).contains(&fps)) {
            return Err("帧率上限须在 1 至 240 fps 之间");
        }
        // Older clients could save sub-Mbps values down to 250 kbps.
        if !(250..=MAX_KBPS).contains(&self.bitrate_kbps()) {
            return Err("视频码率须在 250 至 500000 kbps 之间");
        }
        Ok(self)
    }

    pub fn effective(self, maximum_fps: u32) -> (u32, u32) {
        (
            self.max_fps.unwrap_or(DEFAULT_FPS).min(maximum_fps),
            self.bitrate_kbps(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_presets_follow_the_selected_output() {
        assert_eq!(selected_fps(None, 144), 60);
        assert_eq!(selected_fps(Some(120), 100), 90);
        assert_eq!(selected_fps(Some(120), 75), 60);
        assert_eq!(selected_fps(None, 50), 30);
        assert_eq!(selected_fps(None, 24), 24);
        assert_eq!(selected_fps(Some(15), 120), 30);
        assert_eq!(selected_fps(Some(120), nominal_hz(119)), 120);
        for (reported, expected) in [(143, 144), (164, 165), (239, 240)] {
            let preference = VideoLimits { max_fps: Some(expected), ..Default::default() };
            assert!(preference.validate().is_ok());
            assert_eq!(selected_fps(preference.max_fps, nominal_hz(reported)), expected);
        }
        assert_eq!(selected_fps(Some(240), 120), 120);
    }

    #[test]
    fn bitrate_is_independent_of_frame_rate_and_defaults_for_old_profiles() {
        let limits = VideoLimits {
            max_fps: Some(60),
            max_kbps: Some(2000),
        };
        assert_eq!(limits.validate(), Ok(limits));
        assert_eq!(limits.effective(30), (30, 2000));
        assert_eq!(VideoLimits::default().max_kbps, Some(30_000));
        assert_eq!(VideoLimits { max_fps: None, max_kbps: None }.effective(120), (60, 30_000));
        for kbps in [250, 999, 1000, 38_001, 500_000] {
            let value = VideoLimits { max_kbps: Some(kbps), ..limits };
            assert_eq!(value.validate(), Ok(value));
            assert_eq!(value.effective(30), (30, kbps));
        }
        assert!(
            VideoLimits {
                max_fps: Some(0),
                ..limits
            }
            .validate()
            .is_err()
        );
        assert!(
            VideoLimits {
                max_kbps: Some(MAX_KBPS + 1),
                ..limits
            }
            .validate()
            .is_err()
        );
    }
}
