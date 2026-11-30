/// Quality preference is the upper bound. Measured loss/RTT can lower it without resizing the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Low,
    Balanced,
    High,
}
impl Quality {
    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "low" => Some(Self::Low),
            "balanced" => Some(Self::Balanced),
            "high" => Some(Self::High),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }
    fn lower(self) -> Self {
        match self {
            Self::High => Self::Balanced,
            _ => Self::Low,
        }
    }
    fn higher(self) -> Self {
        match self {
            Self::Low => Self::Balanced,
            _ => Self::High,
        }
    }
}
pub struct AdaptiveQuality {
    preferred: Quality,
    active: Quality,
    previous: Option<(u64, u64)>,
    poor: u8,
    good: u8,
}
impl Default for AdaptiveQuality {
    fn default() -> Self {
        Self {
            preferred: Quality::Balanced,
            active: Quality::Balanced,
            previous: None,
            poor: 0,
            good: 0,
        }
    }
}
impl AdaptiveQuality {
    pub fn prefer(&mut self, quality: Quality) {
        self.preferred = quality;
        self.active = quality;
        self.poor = 0;
        self.good = 0;
    }
    /// Sample receiver RTP counters. Loss is measured over the latest interval, ignoring counter resets.
    pub fn sample(
        &mut self,
        received: u64,
        lost: u64,
        rtt: Option<f64>,
        low_only: bool,
    ) -> Option<Quality> {
        let last = self.previous.replace((received, lost));
        let next = if low_only {
            Quality::Low
        } else {
            let (r, l) = last?;
            let rx = received.checked_sub(r)?;
            let drop = lost.saturating_sub(l);
            if rx + drop < 15 {
                return None;
            }
            let fraction = drop as f64 / (rx + drop) as f64;
            if fraction > 0.025 || rtt.is_some_and(|n| n > 180.) {
                self.poor = self.poor.saturating_add(1);
                self.good = 0;
            } else if fraction < 0.003 && rtt.is_none_or(|n| n < 90.) {
                self.good = self.good.saturating_add(1);
                self.poor = 0;
            } else {
                self.good = 0;
                self.poor = 0;
            }
            if self.poor >= 3 {
                self.active.lower()
            } else if self.good >= 15 {
                self.active.higher().min(self.preferred)
            } else {
                return None;
            }
        };
        if next == self.active {
            return None;
        }
        self.active = next;
        self.poor = 0;
        self.good = 0;
        Some(next)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slows_on_measured_congestion_recovers_only_to_requested_ceiling() {
        let mut control = AdaptiveQuality::default();
        for i in 0..3 {
            assert_eq!(control.sample(i * 100, i * 8, Some(200.), false), None);
        }
        assert_eq!(
            control.sample(300, 24, Some(200.), false),
            Some(Quality::Low)
        );
        let mut restored = None;
        for i in 4..=40 {
            if let Some(q) = control.sample(i * 100, 24, Some(10.), false) {
                restored = Some(q)
            }
        }
        assert_eq!(restored, Some(Quality::Balanced));
        assert_eq!(
            control.sample(4100, 24, Some(10.), true),
            Some(Quality::Low)
        );
    }
}
