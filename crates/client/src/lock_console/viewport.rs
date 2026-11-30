use serde_json::Value;

const PREVIEW_W: u32 = 1280;
const PREVIEW_H: u32 = 800;

/// A visible monitor in the provider's framebuffer. The RFB origin is the top-left
/// of the virtual desktop, which can be well above or left of the Windows primary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Viewport {
    pub frame: (u32, u32),
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn portrait_secondary_and_negative_origins_use_physical_pixels() {
        let monitors = [
            json!({"x":-1440,"y":-1200,"width":1440,"height":2560,"primary":false}),
            json!({"x":0,"y":0,"width":1920,"height":1080,"primary":true}),
        ];
        let jpeg = preview_size((3360, 2560));
        let area = Viewport::legacy(&monitors, jpeg).unwrap();
        assert_eq!(area.pixel(0, 0), (1440, 1200));
        assert_eq!(area.pixel(65535, 65535), (3359, 2279));
        let crop = area.scaled(jpeg);
        assert_eq!(
            (crop.x, crop.y, crop.width, crop.height),
            (450, 375, 600, 338)
        );
        assert!(Viewport::legacy(&monitors, (1280, 720)).is_none());
        assert!(Viewport::legacy(&[], jpeg).is_none());
    }

    #[test]
    fn an_old_frame_is_ineligible_as_soon_as_windows_changes_its_geometry() {
        let primary = [0, 0, 1920, 1080];
        let old_frame = (1920, 1080);
        let marked = Viewport::from_bounds(old_frame, (primary, primary)).unwrap();
        let extended = ([-1440, 0, 1920, 1080], primary);
        assert_eq!(marked, Viewport::full(old_frame));
        assert_eq!(Viewport::from_bounds(old_frame, extended), None);
        let fresh = Viewport::from_bounds((3360, 1080), extended).unwrap();
        assert_eq!(fresh.pixel(0, 0), (1440, 0));
        let reduced = [0, 0, 1280, 720];
        assert_eq!(Viewport::from_bounds(old_frame, (reduced, reduced)), None);
    }

    #[test]
    fn legacy_crop_excludes_the_last_pixel_of_the_left_display() {
        let view = Viewport::primary([-3440, 0, 1920, 1440], [0, 0, 1920, 1080]).unwrap();
        let jpeg = preview_size(view.frame);
        assert_eq!(jpeg.0, 1280);
        let crop = view.scaled(jpeg);
        assert_eq!(crop.x, 822);
        assert!((crop.x - 1) * 5360 / 1280 < 3440 && crop.x * 5360 / 1280 >= 3440);
    }
}

pub(super) fn preview_size((w, h): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(PREVIEW_W) / f64::from(w))
        .min(f64::from(PREVIEW_H) / f64::from(h))
        .min(1.0);
    let dim = |n| (f64::from(n) * scale).round().max(1.0) as u32;
    (dim(w), dim(h))
}

impl Viewport {
    pub fn full(frame: (u32, u32)) -> Self {
        Self {
            frame,
            x: 0,
            y: 0,
            width: frame.0,
            height: frame.1,
        }
    }

    fn primary(desktop: [i64; 4], screen: [i64; 4]) -> Option<Self> {
        let [left, top, right, bottom] = desktop;
        let [x, y, r, b] = screen;
        if x < left || y < top || r > right || b > bottom || x >= r || y >= b {
            return None;
        }
        let width = u16::try_from(right - left).ok()?;
        let height = u16::try_from(bottom - top).ok()?;
        Some(Self {
            frame: (width.into(), height.into()),
            x: (x - left) as u32,
            y: (y - top) as u32,
            width: (r - x) as u32,
            height: (b - y) as u32,
        })
    }

    #[cfg(test)]
    fn from_bounds(frame: (u32, u32), (desktop, primary): ([i64; 4], [i64; 4])) -> Option<Self> {
        Self::primary(desktop, primary).filter(|v| v.frame == frame)
    }

    /// Releases before 0.1.22 sent a JPEG of the whole desktop. Only crop when the
    /// dimensions match that release's encoder and the host described every monitor.
    pub fn legacy(screens: &[Value], jpeg: (u32, u32)) -> Option<Self> {
        let mut desktop = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        let mut primary = None;
        for s in screens {
            let x = i64::from(i32::try_from(s["x"].as_i64()?).ok()?);
            let y = i64::from(i32::try_from(s["y"].as_i64()?).ok()?);
            let w = u16::try_from(s["width"].as_u64()?).ok()?;
            let h = u16::try_from(s["height"].as_u64()?).ok()?;
            if w == 0 || h == 0 {
                return None;
            }
            let rect = [x, y, x + i64::from(w), y + i64::from(h)];
            desktop = [
                desktop[0].min(x),
                desktop[1].min(y),
                desktop[2].max(rect[2]),
                desktop[3].max(rect[3]),
            ];
            if s["primary"].as_bool()? && primary.replace(rect).is_some() {
                return None;
            }
        }
        let view = Self::primary(desktop, primary?)?;
        (preview_size(view.frame) == jpeg).then_some(view)
    }

    pub fn scaled(self, frame: (u32, u32)) -> Self {
        let edge = |pos: u32, from: u32, to: u32| {
            (u64::from(pos) * u64::from(to)).div_ceil(u64::from(from)) as u32
        };
        let x = edge(self.x, self.frame.0, frame.0).min(frame.0 - 1);
        let y = edge(self.y, self.frame.1, frame.1).min(frame.1 - 1);
        let right = edge(self.x + self.width, self.frame.0, frame.0).max(x + 1);
        let bottom = edge(self.y + self.height, self.frame.1, frame.1).max(y + 1);
        Self {
            frame,
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }

    pub fn pixel(self, x: u16, y: u16) -> (u16, u16) {
        let axis = |n, start, span| (start + u32::from(n) * (span - 1u32) / 65535) as u16;
        (axis(x, self.x, self.width), axis(y, self.y, self.height))
    }

    /// Older hosts floor the normalized click back to a pixel. Round up here so
    /// the first and last pixel of the monitor survive both conversions.
    pub fn legacy_click(self, x: u16, y: u16) -> (u16, u16) {
        let (px, py) = self.pixel(x, y);
        let norm = |p, span: u32| (u32::from(p) * 65535).div_ceil((span - 1).max(1)) as u16;
        (norm(px, self.frame.0), norm(py, self.frame.1))
    }
}
