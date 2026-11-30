//! GPU fallback for an ordinary desktop which Desktop Duplication cannot acquire.
use super::{Frame, Pixels};
use anyhow::{Context, Result, ensure};
use windows::{core::Interface, Graphics::{Capture::*, DirectX::{DirectXPixelFormat, Direct3D11::IDirect3DDevice}}, Win32::{
    Foundation::HMODULE, Graphics::{Direct3D::*, Direct3D11::*, Dxgi::*, Gdi::HMONITOR},
    System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    System::Com::CoIncrementMTAUsage,
}};

/// WGC textures, WinRT factory caches and asynchronous Close work can outlive a
/// capture session. Reserve one MTA lease for this worker process, not per display;
/// Windows releases it when the worker exits after all capture/codec threads stop.
fn process_mta() -> Result<()> {
    static MTA: std::sync::OnceLock<std::result::Result<(), i32>> = std::sync::OnceLock::new();
    let result = MTA.get_or_init(|| unsafe { CoIncrementMTAUsage().map(|_| ()).map_err(|e| e.code().0) });
    result.map_err(|code| windows::core::Error::from_hresult(windows::core::HRESULT(code)).into())
}

/// Owns the frame pool and an independent copy; capture never lends a recycled pool texture to an encoder.
pub(super) struct Desktop {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    copy: Option<ID3D11Texture2D>,
}
impl Drop for Desktop {
    fn drop(&mut self) { let _ = self.session.Close(); let _ = self.pool.Close(); }
}
impl Desktop {
    /// Open the already selected monitor on its adapter, without a picker or UI-thread dependency.
    pub fn open(monitor: u64) -> Result<Self> {
        process_mta()?;
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)?; }
        struct Apartment;
        impl Drop for Apartment { fn drop(&mut self) { unsafe { RoUninitialize() } } }
        let _apartment = Apartment;
        ensure!(GraphicsCaptureSession::IsSupported()?, "Windows Graphics Capture unavailable");
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(HMONITOR(monitor as *mut _))? };
        let adapter = super::dxgi::find_output(monitor).ok().map(|(a, _)| a.cast::<IDXGIAdapter>()).transpose()?;
        let (mut device, mut context) = (None, None);
        unsafe { D3D11CreateDevice(adapter.as_ref(),
            if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
            HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION,
            Some(&mut device), None, Some(&mut context))?; }
        let device = device.context("WGC device missing")?;
        let context = context.context("WGC context missing")?;
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size()?)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(true)?;
        // Available on newer Windows; older systems retain their normal capture cadence.
        let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 0 });
        session.StartCapture()?;
        Ok(Self { pool, session, device, context, copy: None })
    }

    /// Drain at most the two pool slots and copy only the latest complete desktop.
    pub fn next(&mut self) -> Result<Option<Frame>> {
        let mut newest = None;
        for _ in 0..2 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(previous) = newest.replace(frame) { let _ = previous.Close(); }
                }
                // windows-rs represents a successful null WinRT interface as Error(S_OK).
                Err(error) if error.code().0 == 0 || error.code() == windows::Win32::Foundation::E_POINTER => break,
                Err(error) => return Err(error.into()),
            }
        }
        let Some(frame) = newest else { return Ok(None); };
        let result = (|| {
            let size = frame.ContentSize()?;
            ensure!(size.Width > 0 && size.Height > 0, "WGC desktop has no pixels");
            let source: ID3D11Texture2D = unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { source.GetDesc(&mut desc); }
            ensure!(desc.Width == size.Width as u32 && desc.Height == size.Height as u32, "WGC display geometry changed");
            let reusable = self.copy.as_ref().is_some_and(|old| {
                let mut spec = D3D11_TEXTURE2D_DESC::default();
                unsafe { old.GetDesc(&mut spec) };
                (spec.Width, spec.Height) == (desc.Width, desc.Height)
            });
            if !reusable {
                desc.Usage = D3D11_USAGE_DEFAULT;
                desc.CPUAccessFlags = 0;
                desc.MiscFlags = 0;
                desc.BindFlags = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut self.copy))?; }
            }
            let copy = self.copy.as_ref().unwrap();
            unsafe { self.context.CopyResource(copy, &source); }
            Ok(Some(Frame { width: desc.Width, height: desc.Height, pixels: Pixels::Texture(copy.clone()) }))
        })();
        frame.Close()?;
        result
    }
}
