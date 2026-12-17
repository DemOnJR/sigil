//! The game's own picture through Windows Graphics Capture: only the game window's content,
//! never the windows above it. Sigil's labels can then stay visible to screen sharing (Discord,
//! OBS) without being read back as part of the game. One capture session per thread, kept
//! while the game window lives; frames are copied to memory only when asked for.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, factory};

use crate::Frame;

struct Capturer {
    hwnd: isize,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// The last picture, given again while the game shows no new frame.
    last: Option<Frame>,
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

thread_local! {
    static CAPTURER: RefCell<Option<Capturer>> = const { RefCell::new(None) };
}

/// The game window's client area, from its own content. `None` when Windows Graphics Capture
/// is unavailable or no frame arrives; callers fall back to copying the screen.
pub fn capture_window(hwnd: isize) -> Option<Frame> {
    CAPTURER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|c| c.hwnd != hwnd) {
            *slot = None;
        }
        if slot.is_none() {
            match Capturer::new(hwnd) {
                Ok(c) => *slot = Some(c),
                Err(error) => {
                    tracing::warn!(%error, "window capture unavailable");
                    return None;
                }
            }
        }
        let capturer = slot.as_mut()?;
        match capturer.frame() {
            Ok(frame) => frame,
            Err(error) => {
                tracing::debug!(%error, "window capture failed; restarting it");
                *slot = None;
                None
            }
        }
    })
}

/// Whether Windows Graphics Capture works here (Windows 10 1903+ with a usable GPU).
pub fn supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

impl Capturer {
    fn new(hwnd: isize) -> windows::core::Result<Self> {
        let mut device = None;
        let mut context = None;
        // SAFETY: plain D3D11 device creation with out-pointers we own.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device: ID3D11Device = device.ok_or_else(windows::core::Error::empty)?;
        let context = context.ok_or_else(windows::core::Error::empty)?;
        let dxgi: IDXGIDevice = device.cast()?;
        // SAFETY: wraps the DXGI device we just created.
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: a live top-level window handle; a stale one makes the call fail.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(hwnd as _))? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // The mouse pointer is not part of the game's picture, and no yellow frame around
        // the game (both are newer Windows features: ignore when missing).
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        tracing::info!(width = size.Width, height = size.Height, "window capture started");
        Ok(Self { hwnd, device, context, winrt_device, pool, session, size, staging: None, last: None })
    }

    fn frame(&mut self) -> windows::core::Result<Option<Frame>> {
        // The newest frame: drain what is queued. A new session needs a moment for its first.
        let deadline = Instant::now() + Duration::from_millis(if self.last.is_some() { 0 } else { 250 });
        let mut newest = None;
        loop {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => newest = Some(frame),
                Err(_) if newest.is_some() || Instant::now() >= deadline => break,
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        let Some(frame) = newest else {
            return Ok(self.last.as_ref().map(|f| Frame { width: f.width, height: f.height, bgra: f.bgra.clone() }));
        };
        let content = frame.ContentSize()?;
        if content.Width != self.size.Width || content.Height != self.size.Height {
            // The game window changed size: frames come at the new size after a recreate.
            self.size = content;
            self.pool.Recreate(&self.winrt_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, content)?;
            self.last = None;
            return Ok(None);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the frame's surface is a D3D11 texture on our device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: out-pointer we own.
        unsafe { texture.GetDesc(&mut desc) };
        let (tw, th) = (desc.Width, desc.Height);
        if self.staging.as_ref().is_none_or(|(_, w, h)| (*w, *h) != (tw, th)) {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut staging = None;
            // SAFETY: valid description and out-pointer.
            unsafe { self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
            self.staging = Some((staging.ok_or_else(windows::core::Error::empty)?, tw, th));
        }
        let (staging, _, _) = self.staging.as_ref().expect("made above");
        // The client area inside the captured window (a windowed game has a title bar and frame).
        let (cx, cy, cw, ch) = client_in_capture(self.hwnd, tw, th);
        let mut bgra = vec![0u8; (cw * ch * 4) as usize];
        // SAFETY: both textures live on our device; the mapped rows are read within the
        // texture's bounds (client rect clamped to it) and unmapped before returning.
        unsafe {
            self.context.CopyResource(staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            for row in 0..ch as usize {
                let src = base.add((cy as usize + row) * pitch + cx as usize * 4);
                let dst = &mut bgra[row * cw as usize * 4..(row + 1) * cw as usize * 4];
                std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), dst.len());
            }
            self.context.Unmap(staging, 0);
        }
        drop(frame);
        let out = Frame { width: cw, height: ch, bgra };
        self.last = Some(Frame { width: out.width, height: out.height, bgra: out.bgra.clone() });
        Ok(Some(out))
    }
}

/// Where the client area sits in a capture of `tw` × `th`: the capture covers the window's
/// visible frame (DWM's extended frame bounds), the client area is inside it.
fn client_in_capture(hwnd: isize, tw: u32, th: u32) -> (u32, u32, u32, u32) {
    let Some(client) = crate::game_rect_of(hwnd) else { return (0, 0, tw, th) };
    let mut frame = RECT::default();
    // SAFETY: out-pointer of the right size; a failure leaves the whole capture in use.
    let ok = unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as _),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !ok {
        return (0, 0, tw, th);
    }
    let x = (client.x - frame.left).clamp(0, tw as i32) as u32;
    let y = (client.y - frame.top).clamp(0, th as i32) as u32;
    let w = (client.width.max(0) as u32).min(tw - x);
    let h = (client.height.max(0) as u32).min(th - y);
    if w == 0 || h == 0 { (0, 0, tw, th) } else { (x, y, w, h) }
}
