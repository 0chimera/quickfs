//! Colors, text and shapes, on top of what fltk draws.

use fltk::draw;
use fltk::enums::{Color, Font};
use fltk::image::SvgImage;
use fltk::prelude::*;
use std::process::Command;

pub const TEXT: Font = Font::Helvetica;
pub const BOLD: Font = Font::HelveticaBold;
pub const MONO: Font = Font::Courier;

#[derive(Clone, Copy)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    pub fn holds(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn inset(&self, by: i32) -> Self {
        Self { x: self.x + by, y: self.y + by, w: self.w - 2 * by, h: self.h - 2 * by }
    }
}

pub struct Theme {
    pub back: Color,
    pub surface: Color,
    pub ink: Color,
    pub muted: Color,
    pub line: Color,
    pub good: Color,
    pub good_text: Color,
    pub bad: Color,
}

impl Theme {
    pub fn system() -> Self {
        let color = Color::from_hex;
        if prefers_dark() {
            Self {
                back: color(0x16181C),
                surface: color(0x1F2227),
                ink: color(0xECEEF1),
                muted: color(0x9AA1AC),
                line: color(0x363B44),
                good: color(0x3DBB78),
                good_text: color(0x5CD394),
                bad: color(0xFF7A66),
            }
        } else {
            Self {
                back: color(0xF3F4F6),
                surface: color(0xFFFFFF),
                ink: color(0x16181D),
                muted: color(0x656B76),
                line: color(0xD8DBE1),
                good: color(0x1E9E5A),
                good_text: color(0x147A44),
                bad: color(0xBE2F1C),
            }
        }
    }
}

fn prefers_dark() -> bool {
    let output = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        // Without this a console window flashes up.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let output = command.args(args).output().map(|o| o.stdout).unwrap_or_default();
        String::from_utf8_lossy(&output).into_owned()
    };
    if cfg!(target_os = "macos") {
        output("defaults", &["read", "-g", "AppleInterfaceStyle"]).contains("Dark")
    } else if cfg!(windows) {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
        output("reg", &["query", key, "/v", "AppsUseLightTheme"]).trim_end().ends_with("0x0")
    } else {
        output("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"])
            .contains("dark")
    }
}

pub fn fill(area: Area, color: Color) {
    draw::draw_rect_fill(area.x, area.y, area.w, area.h, color);
}

pub fn rounded(area: Area, color: Color, radius: i32) {
    draw::set_draw_color(color);
    draw::draw_rounded_rectf(area.x, area.y, area.w, area.h, radius);
}

pub fn baseline(area: &Area, size: i32) -> i32 {
    area.y + (area.h + size * 7 / 10) / 2
}

pub fn text(what: &str, font: Font, size: i32, color: Color, x: i32, y: i32) {
    draw::set_font(font, size);
    draw::set_draw_color(color);
    draw::draw_text(what, x, y);
}

/// Returns how wide the text is.
pub fn text_right(what: &str, font: Font, size: i32, color: Color, right: i32, y: i32) -> i32 {
    draw::set_font(font, size);
    let width = draw::width(what) as i32;
    text(what, font, size, color, right - width, y);
    width
}

pub fn centered(what: &str, font: Font, size: i32, color: Color, area: &Area, y: i32) {
    draw::set_font(font, size);
    let width = draw::width(what) as i32;
    text(what, font, size, color, area.x + (area.w - width) / 2, y);
}

/// Cuts the middle out of text that is too wide, keeping file extensions.
pub fn fit(what: &str, font: Font, size: i32, width: i32) -> String {
    draw::set_font(font, size);
    if draw::width(what) as i32 <= width {
        return what.to_string();
    }
    let chars: Vec<char> = what.chars().collect();
    let mut keep = chars.len() - 1;
    loop {
        let tail = keep / 3;
        let head = keep - tail;
        let short: String =
            chars[..head].iter().chain(&['…']).chain(&chars[chars.len() - tail..]).collect();
        if keep == 0 || draw::width(&short) as i32 <= width {
            return short;
        }
        keep -= 1;
    }
}

pub fn wrap(what: &str, font: Font, size: i32, width: i32) -> Vec<String> {
    draw::set_font(font, size);
    let mut lines = vec![String::new()];
    for word in what.split(' ') {
        let last = lines.last_mut().unwrap();
        let longer = if last.is_empty() { word.to_string() } else { format!("{last} {word}") };
        if last.is_empty() || draw::width(&longer) as i32 <= width {
            *last = longer;
        } else {
            lines.push(word.to_string());
        }
    }
    lines.truncate(5);
    lines.iter().map(|line| fit(line, font, size, width)).collect()
}

/// A bar that fills up from the left.
pub fn progress_bar(area: Area, part: f64, theme: &Theme) {
    let radius = area.h / 2;
    rounded(area, theme.line, radius);
    let filled = (area.w as f64 * part.clamp(0.0, 1.0)) as i32;
    if filled > 0 {
        // Narrower than this it wouldn't be round anymore.
        rounded(Area { w: filled.max(area.h), ..area }, theme.good, radius);
    }
}

pub fn switch(x: i32, y: i32, on: bool, theme: &Theme) {
    let (track, knob) = if on { (theme.good, x + 19) } else { (theme.muted, x + 3) };
    rounded(Area { x, y, w: 38, h: 22 }, track, 11);
    draw::draw_circle_fill(knob, y + 3, 16, theme.surface);
}

pub fn button(label: &str, area: &Area, strong: bool, theme: &Theme) {
    let (ink, back) = if strong { (theme.back, theme.ink) } else { (theme.ink, theme.surface) };
    rounded(*area, if strong { theme.ink } else { theme.line }, 7);
    rounded(area.inset(1), back, 6);
    centered(label, if strong { BOLD } else { TEXT }, 13, ink, area, baseline(area, 13));
}

pub fn gear(color: Color, size: i32) -> Option<SvgImage> {
    let (r, g, b) = color.to_rgb();
    let teeth: String = (0..8)
        .map(|n| {
            format!(r#"<path d="M10.2 1h3.6l.6 4h-4.8z" transform="rotate({} 12 12)"/>"#, n * 45)
        })
        .collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="#{r:02x}{g:02x}{b:02x}">{teeth}</g><circle cx="12" cy="12" r="5.8" fill="none" stroke="#{r:02x}{g:02x}{b:02x}" stroke-width="3.6"/></svg>"##
    );
    let mut image = SvgImage::from_data(&svg).ok()?;
    image.scale(size, size, true, true);
    Some(image)
}
