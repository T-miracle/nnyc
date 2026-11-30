use gpui_kit::*;
use std::sync::{Arc, LazyLock};

/// Public application name; installation paths and enrolled device identities stay compatible.
pub(crate) const NAME: &str = "NN远程";
/// Launcher title used by Windows and accessibility clients.
pub(crate) const HOME_TITLE: &str = "NN远程 · 远程桌面";

/// Return the supplied transparent logo fitted into a square of `size` logical pixels.
pub(crate) fn logo(size: f32) -> Img {
    // Share the decoded image cache across launcher and remote-session windows.
    static IMAGE: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/app-icon.png").to_vec(),
        ))
    });
    img(IMAGE.clone())
        .size(px(size))
        .flex_shrink_0()
        .object_fit(ObjectFit::Contain)
}
