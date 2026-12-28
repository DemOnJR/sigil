//! Global shortcuts: key combinations Windows reports to Sigil whichever program has the
//! keyboard. Only these combinations are reported, nothing else that is typed, and each only
//! while Sigil holds it.

/// A key combination: a key by its Windows number (virtual-key code) and the keys held with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub windows: bool,
    pub key: u16,
}

#[cfg(windows)]
pub use imp::Keys;

#[cfg(windows)]
mod imp {
    use super::Shortcut;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_MESSAGE, RegisterClassW, SetWindowLongPtrW, WM_HOTKEY,
        WNDCLASSW,
    };

    type OnPress = Box<dyn Fn(u32)>;

    /// The shortcuts held for Sigil. Tied to the thread it was made on, whose message loop
    /// delivers the presses.
    pub struct Keys {
        hwnd: HWND,
        /// What the window calls; its address is stored with the window.
        _on_press: Box<OnPress>,
    }

    impl Keys {
        /// `on_press` gets the id of a shortcut when it is pressed: once, however long the
        /// keys are held.
        pub fn new(on_press: impl Fn(u32) + Send + Sync + 'static) -> Option<Self> {
            let on_press: Box<OnPress> = Box::new(Box::new(on_press));
            let class = windows_sys::core::w!("SigilKeys");
            // SAFETY: a window class and a message-only window of our own, made on the calling
            // thread. The address stored with it stays valid: `drop` destroys the window first.
            unsafe {
                let module = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: class, ..std::mem::zeroed() };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(0, class, class, 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), module, std::ptr::null());
                if hwnd.is_null() {
                    return None;
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *on_press) as isize);
                Some(Self { hwnd, _on_press: on_press })
            }
        }

        /// Take a combination for Sigil. The error says why it can't be had (another program
        /// holds it).
        pub fn hold(&self, id: u32, shortcut: Shortcut) -> std::io::Result<()> {
            let held = [(shortcut.control, MOD_CONTROL), (shortcut.alt, MOD_ALT), (shortcut.shift, MOD_SHIFT), (shortcut.windows, MOD_WIN)];
            let with = held.iter().filter(|(on, _)| *on).fold(MOD_NOREPEAT, |all, (_, bit)| all | bit);
            // SAFETY: a registration for our own window.
            if unsafe { RegisterHotKey(self.hwnd, id as i32, with, u32::from(shortcut.key)) } != 0 {
                return Ok(());
            }
            Err(std::io::Error::last_os_error())
        }

        /// Give a combination back to whatever program the player is in.
        pub fn give_back(&self, id: u32) {
            // SAFETY: a registration of our own window; one not held is refused.
            unsafe { UnregisterHotKey(self.hwnd, id as i32) };
        }
    }

    impl Drop for Keys {
        fn drop(&mut self) {
            // SAFETY: our own window, on the thread that made it (the type is not `Send`);
            // whatever was still held is given back with it.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_HOTKEY {
            // SAFETY: null, or the address set in `new`, valid for as long as the window is.
            if let Some(on_press) = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const OnPress).as_ref() } {
                on_press(wparam as u32);
            }
            return 0;
        }
        // SAFETY: the default handling of a message for our own window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_combination_is_held_once_and_given_back() {
            // Ctrl+Alt+Shift+F23: no keyboard has it, so no program uses it.
            let odd = Shortcut { control: true, alt: true, shift: true, windows: false, key: 0x86 };
            let (a, b) = (Keys::new(|_| {}).unwrap(), Keys::new(|_| {}).unwrap());
            a.hold(1, odd).unwrap();
            assert!(b.hold(1, odd).is_err());
            a.give_back(1);
            b.hold(1, odd).unwrap();
            drop(b);
            a.hold(1, odd).unwrap();
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::Keys;

#[cfg(target_os = "linux")]
mod linux {
    use super::Shortcut;
    use crate::x11::Grabs;

    /// The shortcuts held for Sigil. Without an X server there is no game either, and none is
    /// ever pressed.
    pub struct Keys(Option<Grabs>);

    impl Keys {
        /// `on_press` gets the id of a shortcut when it is pressed: once, however long the
        /// keys are held.
        pub fn new(on_press: impl Fn(u32) + Send + Sync + 'static) -> Option<Self> {
            Some(Self(Grabs::new(on_press)))
        }

        pub fn hold(&self, id: u32, shortcut: Shortcut) -> std::io::Result<()> {
            self.0.as_ref().map_or(Ok(()), |grabs| grabs.hold(id, shortcut))
        }

        pub fn give_back(&self, id: u32) {
            if let Some(grabs) = &self.0 {
                grabs.give_back(id);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub struct Keys;

#[cfg(not(any(windows, target_os = "linux")))]
impl Keys {
    pub fn new(_: impl Fn(u32) + Send + Sync + 'static) -> Option<Self> {
        Some(Self)
    }
    pub fn hold(&self, _: u32, _: Shortcut) -> std::io::Result<()> {
        Ok(())
    }
    pub fn give_back(&self, _: u32) {}
}
