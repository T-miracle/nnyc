use super::{Frame, Pixels, gdi};
use anyhow::{Context, Result, bail, ensure};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

pub(super) enum Acquisition {
    Image(Frame),
    Unchanged,
    /// The pointer moved, but the initial texture has no portable image of the desktop.
    PointerNeedsGdi,
}

pub(super) struct Desktop {
    duplication: IDXGIOutputDuplication,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    monitor: u64,
    gpu: bool,
    rotation: DXGI_MODE_ROTATION,
    pointer: bool,
    copy: Option<ID3D11Texture2D>,
    readback: Option<(ID3D11Texture2D, gdi::Bitmap)>,
}

/// Fresh D3D resources, before any thread-affine GDI fallback has been created.
pub(super) struct Resources {
    duplication: IDXGIOutputDuplication,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    rotation: DXGI_MODE_ROTATION,
}

pub(super) fn find_output(monitor: u64) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    for i in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(i) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e.into()),
        };
        for j in 0.. {
            let output = match unsafe { adapter.EnumOutputs(j) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            let desc = unsafe { output.GetDesc()? };
            if desc.Monitor.0 as u64 == monitor && desc.AttachedToDesktop.as_bool() {
                return Ok((adapter, output.cast()?));
            }
        }
    }
    bail!("DXGI could not find the selected display")
}

pub(crate) fn adapter_vendor(monitor: u64) -> Option<u32> {
    if monitor == 0 { return None; }
    let (adapter, _) = find_output(monitor).ok()?;
    unsafe { adapter.GetDesc1().ok().map(|desc| desc.VendorId) }
}

fn has_bgra_image(format: DXGI_FORMAT, info: &DXGI_OUTDUPL_FRAME_INFO) -> Result<bool> {
    if matches!(
        format,
        DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_TYPELESS
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
    ) {
        return Ok(true);
    }
    // A cursor-only notification can expose an FP16 resource even when the next
    // actual desktop update honors the negotiated BGRA format.
    if info.LastPresentTime == 0 && info.AccumulatedFrames == 0 {
        return Ok(false);
    }
    bail!(
        "Unsupported desktop surface format {} (expected BGRA8)",
        format.0
    )
}

impl Resources {
    pub fn open(monitor: u64) -> Result<Self> {
        let (adapter, output) = find_output(monitor)?;
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                &adapter.cast::<IDXGIAdapter>()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.context("Missing D3D11 device")?;
            let context = context.context("Missing D3D11 context")?;
            let duplication = match output.cast::<IDXGIOutput5>() {
                Ok(output5) => output5
                    .DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])
                    .or_else(|_| output.DuplicateOutput(&device))?,
                Err(_) => output.DuplicateOutput(&device)?,
            };
            let rotation = duplication.GetDesc().Rotation;
            Ok(Self {
                duplication,
                device,
                context,
                rotation,
            })
        }
    }
}

impl Desktop {
    pub fn new(resources: Resources, monitor: u64, gpu: bool) -> Self {
        let Resources { duplication, device, context, rotation } = resources;
        Self { duplication, device, context, monitor, gpu, rotation,
            pointer: false, copy: None, readback: None }
    }

    pub fn next(&mut self) -> Result<Acquisition> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe {
            self.duplication
                .AcquireNextFrame(4, &mut info, &mut resource)
        } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquisition::Unchanged),
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        if info.LastMouseUpdateTime != 0 {
            self.pointer = info.PointerPosition.Visible.as_bool();
        }
        // The encoder must never retain the acquired desktop texture past ReleaseFrame.
        let result = (|| {
            let texture: ID3D11Texture2D = resource.context("Empty acquired frame")?.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                texture.GetDesc(&mut desc);
            }
            let rect = gdi::monitor_rect(self.monitor)?;
            let rotated = matches!(
                self.rotation,
                DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270
            );
            let size = if rotated {
                (desc.Height, desc.Width)
            } else {
                (desc.Width, desc.Height)
            };
            ensure!(
                size == (
                    (rect.right - rect.left) as u32,
                    (rect.bottom - rect.top) as u32
                ),
                "Display geometry changed"
            );
            if !has_bgra_image(desc.Format, &info)? {
                return Ok(Acquisition::PointerNeedsGdi);
            }
            // Some drivers return a typeless resource for an explicitly negotiated BGRA output.
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            let frame = if self.gpu
                && matches!(
                    self.rotation,
                    DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED
                ) {
                self.copy_gpu(&texture, desc, rect)
            } else {
                self.copy_cpu(&texture, desc, rect)
            };
            frame.map(Acquisition::Image)
        })();
        unsafe {
            self.duplication.ReleaseFrame()?;
        }
        // Release the duplication image before asking GDI for the composited desktop.
        if let Ok(Acquisition::PointerNeedsGdi) = &result
            && let Some(texture) = &self.copy
        {
            return refresh_pointer_texture(
                texture,
                gdi::monitor_rect(self.monitor)?,
                gdi::capture_to,
            );
        }
        result
    }

    fn texture(&self, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        let mut t = None;
        unsafe {
            self.device.CreateTexture2D(desc, None, Some(&mut t))?;
        }
        t.context("Cannot allocate capture texture")
    }

    fn copy_gpu(
        &mut self,
        src: &ID3D11Texture2D,
        mut desc: D3D11_TEXTURE2D_DESC,
        rect: windows_sys::Win32::Foundation::RECT,
    ) -> Result<Frame> {
        // This thread also submits the video-processor blit before the next copy.
        let same_size = self.copy.as_ref().is_some_and(|texture| {
            let mut old = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut old) };
            (old.Width, old.Height) == (desc.Width, desc.Height)
        });
        if !same_size {
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;
            desc.MiscFlags = D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32;
            desc.CPUAccessFlags = 0;
            self.copy = Some(self.texture(&desc)?);
        }
        let texture = self.copy.as_ref().unwrap();
        unsafe {
            self.context.CopyResource(texture, src);
        }
        if self.pointer {
            let surface: IDXGISurface1 = texture.cast()?;
            let dc = unsafe { surface.GetDC(false)? };
            gdi::cursor(dc.0, rect);
            unsafe {
                surface.ReleaseDC(None)?;
            }
        }
        Ok(Frame {
            pixels: Pixels::Texture(texture.clone()),
            width: desc.Width,
            height: desc.Height,
        })
    }

    fn copy_cpu(
        &mut self,
        src: &ID3D11Texture2D,
        mut desc: D3D11_TEXTURE2D_DESC,
        rect: windows_sys::Win32::Foundation::RECT,
    ) -> Result<Frame> {
        if self.readback.as_ref().is_none_or(|(_, b)| !b.fits(rect)) {
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            self.readback = Some((self.texture(&desc)?, gdi::Bitmap::new(rect)?));
        }
        let (staging, dib) = self.readback.as_mut().unwrap();
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopyResource(&*staging, src);
            self.context
                .Map(&*staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let bytes = std::slice::from_raw_parts(
                map.pData.cast(),
                map.RowPitch as usize * desc.Height as usize,
            );
            orient(
                bytes,
                map.RowPitch as usize,
                desc.Width as usize,
                desc.Height as usize,
                self.rotation,
                dib.pixels(),
            );
            self.context.Unmap(&*staging, 0);
        }
        Ok(dib.finish(self.pointer))
    }
}

// Preserve the encoder's GPU input and refresh both the old and new cursor locations.
// The source is GDI only on this exceptional notification; normal DXGI frames stay on GPU.
fn refresh_pointer_texture(
    texture: &ID3D11Texture2D,
    rect: windows_sys::Win32::Foundation::RECT,
    paint: impl FnOnce(
        windows_sys::Win32::Graphics::Gdi::HDC,
        windows_sys::Win32::Foundation::RECT,
    ) -> Result<()>,
) -> Result<Acquisition> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if (desc.Width, desc.Height)
        != (
            (rect.right - rect.left) as u32,
            (rect.bottom - rect.top) as u32,
        )
    {
        // A mode change can arrive before the first desktop image of its new size.
        return Ok(Acquisition::PointerNeedsGdi);
    }
    let surface: IDXGISurface1 = texture.cast()?;
    let dc = unsafe { surface.GetDC(true)? };
    let result = paint(dc.0, rect);
    unsafe { surface.ReleaseDC(None)? };
    result?;
    Ok(Acquisition::Image(Frame {
        width: desc.Width,
        height: desc.Height,
        pixels: Pixels::Texture(texture.clone()),
    }))
}

// DXGI supplies an unrotated surface even when the desktop is in portrait mode.
fn orient(
    src: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    rotation: DXGI_MODE_ROTATION,
    dst: &mut [u8],
) {
    for (y, row) in src.chunks_exact(pitch).take(h).enumerate() {
        if matches!(
            rotation,
            DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED
        ) {
            dst[y * w * 4..(y + 1) * w * 4].copy_from_slice(&row[..w * 4]);
            continue;
        }
        for (x, pixel) in row[..w * 4].chunks_exact(4).enumerate() {
            let idx = match rotation {
                DXGI_MODE_ROTATION_ROTATE90 => x * h + (h - 1 - y),
                DXGI_MODE_ROTATION_ROTATE270 => (w - 1 - x) * h + y,
                _ => (h - 1 - y) * w + (w - 1 - x),
            } * 4;
            dst[idx..idx + 4].copy_from_slice(pixel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_repaint_reuses_gpu_texture_and_erases_previous_cursor() -> Result<()> {
        use windows_sys::Win32::{
            Foundation::RECT,
            Graphics::Gdi::{BLACKNESS, GetPixel, PatBlt},
            UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, IDC_ARROW, LoadCursorW},
        };
        let rect = RECT {
            left: 0,
            top: 0,
            right: 96,
            bottom: 48,
        };
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 96,
            Height: 48,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            MiscFlags: D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            device
                .unwrap()
                .CreateTexture2D(&desc, None, Some(&mut texture))?
        };
        let texture = texture.unwrap();
        let surface: IDXGISurface1 = texture.cast()?;
        assert!(matches!(
            refresh_pointer_texture(&texture, RECT { right: 160, ..rect }, |_, _| panic!(
                "stale size"
            ))?,
            Acquisition::PointerNeedsGdi
        ));
        let arrow = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) };
        ensure!(!arrow.is_null());
        // A failed painter must release the DC so the next refresh succeeds.
        assert!(
            refresh_pointer_texture(&texture, rect, |_, _| bail!("fixture paint failed")).is_err()
        );
        for x in [4, 52] {
            let Acquisition::Image(frame) = refresh_pointer_texture(&texture, rect, |dc, _| {
                ensure!(unsafe { PatBlt(dc, 0, 0, 96, 48, BLACKNESS) } != 0);
                ensure!(
                    unsafe {
                        DrawIconEx(dc, x, 8, arrow, 24, 24, 0, std::ptr::null_mut(), DI_NORMAL)
                    } != 0
                );
                Ok(())
            })?
            else {
                bail!("expected a GPU frame")
            };
            let Pixels::Texture(refreshed) = frame.pixels else {
                bail!("input type changed")
            };
            assert_eq!(refreshed.as_raw(), texture.as_raw());
            assert_eq!((frame.width, frame.height), (96, 48));
            let dc = unsafe { surface.GetDC(false)? };
            let bright = |left| {
                (8..32).any(|y| {
                    (left..left + 24).any(|col| {
                        let pixel = unsafe { GetPixel(dc.0, col, y) };
                        pixel != 0 && pixel != 0xffff_ffff
                    })
                })
            };
            let at_new = bright(x);
            let at_other = bright(if x == 4 { 52 } else { 4 });
            unsafe { surface.ReleaseDC(None)? };
            assert!(
                at_new && !at_other,
                "cursor must move across the same GPU surface"
            );
        }
        Ok(())
    }

    #[test]
    fn fp16_pointer_before_bgra_desktop_retains_duplication() -> Result<()> {
        let mut pointer = DXGI_OUTDUPL_FRAME_INFO::default();
        pointer.LastMouseUpdateTime = 1;
        assert!(!has_bgra_image(DXGI_FORMAT_R16G16B16A16_FLOAT, &pointer)?);
        assert!(has_bgra_image(DXGI_FORMAT_B8G8R8A8_UNORM, &pointer)?);
        for (time, accumulated) in [(1, 1), (1, 0), (0, 1)] {
            let desktop = DXGI_OUTDUPL_FRAME_INFO {
                LastPresentTime: time,
                AccumulatedFrames: accumulated,
                ..Default::default()
            };
            assert!(has_bgra_image(DXGI_FORMAT_R16G16B16A16_FLOAT, &desktop).is_err());
            assert!(has_bgra_image(DXGI_FORMAT_B8G8R8A8_UNORM, &desktop)?);
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires an unlocked Windows desktop"]
    fn acquires_native_frame_on_selected_display() -> Result<()> {
        crate::overlay::init_dpi();
        let device = std::env::var("DESK_TEST_CAPTURE_DEVICE").ok();
        let monitor = crate::overlay::selected_monitor(
            -1,
            crate::overlay::monitor_handle(device.as_deref())?,
        )?;
        let mut cap = Desktop::new(Resources::open(monitor)?, monitor, true);
        for _ in 0..180 {
            if let Acquisition::Image(frame) = cap.next()? {
                ensure!(frame.width > 0 && frame.height > 0);
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        bail!("No desktop frame from DXGI")
    }

    #[test]
    fn rotates_non_square_padded_desktop_to_display_coordinates() {
        let src = [1u8, 2, 3, 0, 4, 5, 6, 0]
            .into_iter()
            .flat_map(|v| [v; 4])
            .collect::<Vec<_>>();
        for (rotation, expected) in [
            (DXGI_MODE_ROTATION_IDENTITY, [1, 2, 3, 4, 5, 6]),
            (DXGI_MODE_ROTATION_ROTATE90, [4, 1, 5, 2, 6, 3]),
            (DXGI_MODE_ROTATION_ROTATE180, [6, 5, 4, 3, 2, 1]),
            (DXGI_MODE_ROTATION_ROTATE270, [3, 6, 2, 5, 1, 4]),
        ] {
            let mut out = [0; 24];
            orient(&src, 16, 3, 2, rotation, &mut out);
            assert_eq!(
                out.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>(),
                expected
            );
        }
    }
}
