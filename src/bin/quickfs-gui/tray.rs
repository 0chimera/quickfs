//! The icon in the tray, or in the menu bar of a Mac. It's how to get back to
//! a closed window, and how to really quit.

use fltk::image::PngImage;
use fltk::prelude::*;

/// What someone chose in the tray.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wish {
    Open,
    Quit,
}

const OPEN: &str = "Open QuickFS";
const QUIT: &str = "Quit";

pub use system::Tray;

/// Red, green, blue and opacity of each pixel, and how wide it is.
fn pixels(png: &[u8]) -> Option<(Vec<u8>, u32)> {
    let image = PngImage::from_data(png).ok()?.to_rgb().ok()?;
    Some((image.to_rgb_data(), image.data_w() as u32))
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::StandardItem;
    use ksni::{Icon, MenuItem};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub struct Tray {
        handle: Handle<Item>,
        /// Not every desktop has a tray, and some only show it later.
        visible: Arc<AtomicBool>,
    }

    struct Item {
        icons: Vec<Icon>,
        visible: Arc<AtomicBool>,
        wish: Box<dyn Fn(Wish) + Send + Sync>,
    }

    impl Tray {
        /// Fails if this desktop will never have a tray.
        pub fn new(wish: impl Fn(Wish) + Send + Sync + 'static) -> Option<Self> {
            let icon = |png| {
                let (mut data, side) = pixels(png)?;
                // This wants the opacity first.
                data.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.rotate_right(1));
                Some(Icon { width: side as i32, height: side as i32, data })
            };
            let small = icon(include_bytes!("../../../assets/icon-32.png"));
            let big = icon(include_bytes!("../../../assets/icon-64.png"));
            let visible = Arc::new(AtomicBool::new(true));
            let item = Item {
                icons: small.into_iter().chain(big).collect(),
                visible: visible.clone(),
                wish: Box::new(wish),
            };
            let handle = item.assume_sni_available(true).spawn().ok()?;
            Some(Self { handle, visible })
        }

        pub fn is_visible(&self) -> bool {
            self.visible.load(Ordering::Relaxed)
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            self.handle.shutdown().wait();
        }
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "quickfs".into()
        }

        fn title(&self) -> String {
            "QuickFS".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            self.icons.clone()
        }

        fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
            (self.wish)(Wish::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let item = |label: &str, wish| {
                let activate = Box::new(move |item: &mut Self, _| (item.wish)(wish));
                StandardItem { label: label.into(), activate, ..Default::default() }.into()
            };
            vec![item(OPEN, Wish::Open), MenuItem::Separator, item(QUIT, Wish::Quit)]
        }

        fn tray_available(&self) {
            self.visible.store(true, Ordering::Relaxed);
        }

        fn tray_unavailable(&self, _reason: ksni::Error) -> bool {
            self.visible.store(false, Ordering::Relaxed);
            // Keep waiting for one.
            true
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod system {
    use super::*;
    use std::sync::Arc;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    pub struct Tray {
        _icon: TrayIcon,
    }

    impl Tray {
        /// The display has to be open already.
        pub fn new(wish: impl Fn(Wish) + Send + Sync + 'static) -> Option<Self> {
            let png: &[u8] = if cfg!(windows) {
                include_bytes!("../../../assets/icon-32.png")
            } else {
                include_bytes!("../../../assets/icon-64.png")
            };
            let (data, side) = pixels(png)?;
            let icon = Icon::from_rgba(data, side, side).ok()?;

            let (open, quit) = (MenuItem::new(OPEN, true, None), MenuItem::new(QUIT, true, None));
            let menu = Menu::new();
            menu.append_items(&[&open, &PredefinedMenuItem::separator(), &quit]).ok()?;
            let wish = Arc::new(wish);
            let (open, quit) = (open.id().clone(), quit.id().clone());
            let chosen = wish.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                if event.id == open {
                    chosen(Wish::Open);
                } else if event.id == quit {
                    chosen(Wish::Quit);
                }
            })));
            // On a Mac, any click opens the menu.
            if cfg!(windows) {
                TrayIconEvent::set_event_handler(Some(move |event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        wish(Wish::Open);
                    }
                }));
            }
            let icon = TrayIconBuilder::new()
                .with_icon(icon)
                .with_tooltip("QuickFS")
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(!cfg!(windows))
                .build()
                .ok()?;
            Some(Self { _icon: icon })
        }

        pub fn is_visible(&self) -> bool {
            true
        }
    }
}
