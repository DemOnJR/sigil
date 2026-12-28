//! The tray icon: a left click opens the settings, and the menu has Settings and Quit.

pub use imp::show;

#[cfg(windows)]
mod imp {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    /// The Sigil mark for the tray: the exe's own icon resource (the same picture as the exe and
    /// window icons), or the same mark drawn here if the resource can't be loaded.
    fn picture() -> tray_icon::Icon {
        tray_icon::Icon::from_resource(1, Some((32, 32)))
            .or_else(|_| tray_icon::Icon::from_rgba(crate::icon::rgba(32), 32, 32))
            .expect("tray icon")
    }

    /// The icon is there for as long as what is returned.
    pub fn show(_: &tokio::runtime::Handle, open: impl Fn() + Send + Sync + 'static, quit: impl Fn() + Send + Sync + 'static) -> Option<TrayIcon> {
        let open = std::sync::Arc::new(open);
        let menu = Menu::new();
        let open_item = MenuItem::new("Settings…", true, None);
        let quit_item = MenuItem::new("Quit Sigil", true, None);
        menu.append_items(&[&open_item, &PredefinedMenuItem::separator(), &quit_item]).ok();
        let (open_id, quit_id) = (open_item.id().clone(), quit_item.id().clone());
        let from_menu = open.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            if e.id == open_id {
                from_menu();
            } else if e.id == quit_id {
                quit();
            }
        }));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            // A left click opens the settings at once; the menu (Quit) is on right click.
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                open();
            }
        }));
        TrayIconBuilder::new()
            .with_tooltip("Sigil · Path of Exile 2 prices")
            .with_icon(picture())
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|err| tracing::warn!(%err, "no tray icon"))
            .ok()
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use ksni::menu::{MenuItem, StandardItem};
    use ksni::{Icon, ToolTip, Tray, TrayMethods};

    struct Sigil<O, Q> {
        open: O,
        quit: Q,
    }

    impl<O: Fn() + Send + Sync + 'static, Q: Fn() + Send + Sync + 'static> Tray for Sigil<O, Q> {
        fn id(&self) -> String {
            "sigil".into()
        }

        fn title(&self) -> String {
            "Sigil".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            [22, 32, 48]
                .map(|side| {
                    let mut data = crate::icon::rgba(side);
                    // Alpha first, as the tray wants it.
                    data.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.rotate_right(1));
                    Icon { width: side as i32, height: side as i32, data }
                })
                .into()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip { title: "Sigil · Path of Exile 2 prices".into(), ..Default::default() }
        }

        fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
            (self.open)();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem { label: "Settings…".into(), activate: Box::new(|s: &mut Self, _| (s.open)()), ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: "Quit Sigil".into(), activate: Box::new(|s: &mut Self, _| (s.quit)()), ..Default::default() }.into(),
            ]
        }
    }

    /// The icon is there for as long as the program runs. A desktop without a tray has none:
    /// starting Sigil again then opens the settings.
    pub fn show(rt: &tokio::runtime::Handle, open: impl Fn() + Send + Sync + 'static, quit: impl Fn() + Send + Sync + 'static) {
        rt.spawn(async move {
            match (Sigil { open, quit }).assume_sni_available(true).spawn().await {
                Ok(handle) => {
                    let _shown = handle;
                    std::future::pending::<()>().await;
                }
                Err(err) => tracing::warn!(%err, "no tray icon: start Sigil again to open its settings"),
            }
        });
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn show(_: &tokio::runtime::Handle, _: impl Fn() + Send + Sync + 'static, _: impl Fn() + Send + Sync + 'static) {}
}
