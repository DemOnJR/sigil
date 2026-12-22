//! The graphics device that GPUI draws the price popup and the settings with. It costs about
//! 25 MB, two dozen threads of the graphics driver and a wake-up for every picture of the
//! monitor, so it is there only while a window is open or was a moment ago. The prices over
//! the game and the rates bar do not need it.
//!
//! GPUI makes it on the UI thread, which takes a tenth of a second at best and a whole one
//! with the game running, and nothing on screen would change meanwhile. So while there are
//! items on screen, and a price may be asked for at any moment, Sigil holds a device of its
//! own: made in the background, never drawn with, and with nothing to wake up for. It keeps
//! the driver loaded and set up, and GPUI's own device is there in a fraction of the time.

use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, Global, GraphicalEnvironment, WindowingRequest};

/// How often to look whether the devices are still needed.
const LOOK: Duration = Duration::from_secs(60);
/// How long one is kept after it last was. More than `LOOK`: of a window it is only known
/// that it was open at the last look.
const KEEP: Duration = Duration::from_secs(90);
/// The same on a PC where making a device takes longer than `TOO_SLOW`. Virus scanners can
/// hold up every thread the driver starts, and the player would wait for it time and again.
const KEEP_SLOW: Duration = Duration::from_secs(15 * 60);
const TOO_SLOW: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Gpu {
    /// There are items on screen.
    items: bool,
    /// When a window was last open or about to be.
    window: Option<Instant>,
    /// When one was last to be expected: it was there, or there were items on screen.
    expected: Option<Instant>,
    /// Making a device takes long on this PC.
    slow: bool,
    spare: Spare,
    /// `settle` is called every `LOOK`.
    watched: bool,
}

impl Global for Gpu {}

/// The device that is only held.
#[derive(Default)]
enum Spare {
    #[default]
    None,
    Making,
    There(Device),
    /// It could not be had. Asked for again once GPUI has had one.
    Refused,
}

#[cfg(windows)]
type Device = windows::Win32::Graphics::Direct3D11::ID3D11Device;
#[cfg(not(windows))]
type Device = ();

/// Make a device the way GPUI does: on the first graphics card.
#[cfg(windows)]
fn make() -> Option<Device> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
    let mut device = None;
    // SAFETY: `device` outlives the call, which fills it in only when it succeeds.
    let made = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    };
    if let Err(err) = made {
        tracing::info!(%err, "no graphics device to hold ready");
    }
    device
}

#[cfg(not(windows))]
fn make() -> Option<Device> {
    None
}

/// A window is about to open: have GPUI's device there to draw it with.
pub fn need(cx: &mut App) {
    let gpu = cx.default_global::<Gpu>();
    gpu.window = Some(Instant::now());
    gpu.expected = gpu.window;
    if cx.graphical_environment().is_none() {
        let started = Instant::now();
        let made = cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect()));
        let took = started.elapsed();
        let there = cx.graphical_environment().is_some();
        let gpu = cx.default_global::<Gpu>();
        tracing::info!(there, ?took, ready = matches!(gpu.spare, Spare::There(_)), "graphics device");
        if there {
            gpu.slow |= took > TOO_SLOW;
            if matches!(gpu.spare, Spare::Refused) {
                gpu.spare = Spare::None;
            }
        }
        cx.spawn(async move |_: &mut AsyncApp| {
            if let Err(err) = made.await {
                tracing::warn!(%err, "no graphics device: Sigil's windows can't be shown");
            }
        })
        .detach();
    }
    settle(cx);
}

/// There are items on screen, or none any more. While there are, a window may be asked for at
/// any moment: the driver is made ready, so that it comes at once. Never waits for that.
pub fn expect(cx: &mut App, items: bool) {
    cx.default_global::<Gpu>().items = items;
    settle(cx);
}

/// Bring the devices in line with what is needed now.
fn settle(cx: &mut App) {
    let now = Instant::now();
    let window = !cx.windows().is_empty();
    let there = cx.graphical_environment().is_some();
    let background = cx.background_executor().clone();
    let gpu = cx.default_global::<Gpu>();
    if window {
        gpu.window = Some(now);
    }
    if window || gpu.items {
        gpu.expected = Some(now);
    }
    let within = |at: Option<Instant>, keep: Duration| at.is_some_and(|at| now.duration_since(at) < keep);
    let drawing = within(gpu.window, KEEP);
    let expected = within(gpu.expected, if gpu.slow { KEEP_SLOW } else { KEEP });
    // GPUI's own keeps the driver ready just as well, for as long as it stays.
    let hold = expected && !(there && drawing);
    let mut missing = false;
    match std::mem::take(&mut gpu.spare) {
        // Away from the UI thread: the driver takes a moment to shut down.
        Spare::There(device) if !hold => background.spawn(async move { drop(device) }).detach(),
        Spare::None if hold => {
            gpu.spare = Spare::Making;
            missing = true;
        }
        spare => gpu.spare = spare,
    }
    let making = matches!(gpu.spare, Spare::Making);
    if missing {
        make_spare(cx);
    }
    // Not before the spare is there, where there is to be one: the driver then stays loaded.
    if there && !drawing && !(hold && making) {
        cx.request_windowing(WindowingRequest::Headless).detach();
        tracing::info!("graphics device let go");
    }
    if any(cx) {
        watch(cx);
    }
}

/// Make the spare, in the background.
fn make_spare(cx: &mut App) {
    let making = cx.background_executor().spawn(async {
        let started = Instant::now();
        (make(), started.elapsed())
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let (made, took) = making.await;
        tracing::info!(there = made.is_some(), ?took, "graphics device held ready");
        cx.update(|cx| {
            let gpu = cx.default_global::<Gpu>();
            gpu.slow |= took > TOO_SLOW;
            gpu.spare = made.map_or(Spare::Refused, Spare::There);
            settle(cx);
        });
    })
    .detach();
}

/// Whether there is a device, or one on its way.
fn any(cx: &mut App) -> bool {
    cx.graphical_environment().is_some() || matches!(cx.default_global::<Gpu>().spare, Spare::Making | Spare::There(_))
}

/// Look again every now and then, until there is no device left that may have to go.
fn watch(cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<Gpu>().watched, true) {
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(LOOK).await;
            let more = cx.update(|cx| {
                settle(cx);
                let any = any(cx);
                cx.default_global::<Gpu>().watched = any;
                any
            });
            if !more {
                break;
            }
        }
    })
    .detach();
}
