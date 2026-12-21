//! Where things are in the window, and what they look like.

use crate::draw::*;
use crate::state::{App, OutcomeKind, Question, Reach, Row, Sending};
use fltk::draw;
use fltk::prelude::*;
use quickfs::human_bytes;
use std::time::Duration;

pub const WIDTH: i32 = 320;
pub const HEIGHT: i32 = 500;
const MARGIN: i32 = 14;
const HEADER: i32 = 72;
const ROW: i32 = 36;
const FOOTER: i32 = 50;
/// The drop area never gets smaller than this, however long the list is.
const MIN_DROP: i32 = 156;

/// What is under the pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Nothing,
    Settings,
    CopyId,
    Row(usize),
    RemoveRow(usize),
    AddById,
    Drop,
    CancelSending,
    CancelAsking,
    Yes,
    No,
    Notice,
    Folder,
    Internet,
    Disallow(usize),
}

pub struct Layout {
    settings: Area,
    id: Area,
    /// Visible rows, starting with `App::first_row`.
    pub rows: Vec<Area>,
    pub add: Area,
    drop: Area,
    /// Bottom of the drop area: one button, or two next to each other.
    button: Area,
    buttons: [Area; 2],
    footer: Area,
    folder: Area,
    internet: Area,
    /// Visible devices on the settings page.
    pub allowed: Vec<Area>,
}

impl App {
    pub fn layout(&self, w: i32, h: i32) -> Layout {
        let inner = w - 2 * MARGIN;
        let room = (h - HEADER - ROW - FOOTER - MIN_DROP - 8) / ROW;
        let visible = (self.rows.len() - self.first_row).min(room.max(1) as usize);
        let row = |n: usize| Area { x: MARGIN, y: HEADER + n as i32 * ROW, w: inner, h: ROW };
        let add = row(visible);
        let top = add.y + ROW + 8;
        let drop = Area { x: MARGIN, y: top, w: inner, h: h - FOOTER - top };
        let button = |x, w| Area { x, y: drop.y + drop.h - 42, w, h: 28 };
        let middle = drop.x + drop.w / 2;

        let allowed_top = HEADER + 156;
        let room = ((h - FOOTER - allowed_top) / ROW).max(1) as usize;
        let allowed = (self.allowed.len() - self.first_allowed).min(room);
        Layout {
            settings: Area { x: w - MARGIN - 26, y: 8, w: 34, h: 30 },
            id: Area { x: 0, y: 34, w, h: 28 },
            rows: (0..visible).map(row).collect(),
            add,
            drop,
            button: button(middle - 42, 84),
            buttons: [button(middle - 100, 94), button(middle + 6, 94)],
            footer: Area { x: MARGIN, y: h - FOOTER, w: inner, h: FOOTER },
            folder: Area { x: MARGIN, y: HEADER + 24, w: inner, h: 42 },
            internet: Area { x: MARGIN, y: HEADER + 78, w: inner, h: 42 },
            allowed: (0..allowed)
                .map(|n| Area { x: MARGIN, y: allowed_top + n as i32 * ROW, w: inner, h: ROW })
                .collect(),
        }
    }

    pub fn hit(&self, layout: &Layout, point: (i32, i32)) -> Hit {
        let row_at = |rows: &[Area]| rows.iter().position(|row| row.holds(point));
        // Where the × or the word on the right of a row is.
        let at_the_end = |row: &Area, width| point.0 > row.x + row.w - width;
        if layout.settings.holds(point) {
            return Hit::Settings;
        }
        if layout.id.holds(point) {
            return Hit::CopyId;
        }
        if layout.footer.holds(point) {
            let clickable = self.incoming.is_empty()
                && self.notice.as_ref().is_some_and(|notice| notice.action.is_some());
            return if clickable { Hit::Notice } else { Hit::Nothing };
        }
        if self.settings_open {
            if layout.folder.holds(point) {
                return Hit::Folder;
            }
            if layout.internet.holds(point) {
                return Hit::Internet;
            }
            return match row_at(&layout.allowed) {
                Some(n) if at_the_end(&layout.allowed[n], 70) => {
                    Hit::Disallow(self.first_allowed + n)
                }
                _ => Hit::Nothing,
            };
        }
        if let Some(n) = row_at(&layout.rows) {
            let index = self.first_row + n;
            return match &self.rows[index] {
                Row::Heading => Hit::Nothing,
                Row::Saved { .. } if at_the_end(&layout.rows[n], 30) => Hit::RemoveRow(index),
                _ => Hit::Row(index),
            };
        }
        if layout.add.holds(point) {
            return Hit::AddById;
        }
        if !layout.drop.holds(point) {
            return Hit::Nothing;
        }
        if !self.questions.is_empty() {
            return match layout.buttons.iter().position(|button| button.holds(point)) {
                Some(0) => Hit::No,
                Some(_) => Hit::Yes,
                None => Hit::Nothing,
            };
        }
        let cancel = layout.button.holds(point);
        if self.asking.is_some() {
            return if cancel { Hit::CancelAsking } else { Hit::Nothing };
        }
        if self.sending.is_some() {
            return if cancel { Hit::CancelSending } else { Hit::Nothing };
        }
        if self.device().is_some() { Hit::Drop } else { Hit::Nothing }
    }

    pub fn paint(&self, w: i32, h: i32) {
        let theme = &self.theme;
        let layout = self.layout(w, h);
        fill(Area { x: 0, y: 0, w, h }, theme.back);
        self.paint_header(&layout, w);
        if self.settings_open {
            self.paint_settings(&layout);
        } else {
            for (n, row) in layout.rows.iter().enumerate() {
                self.paint_row(self.first_row + n, row);
            }
            if self.adding {
                // The text field itself sits on top of this.
                let field = Area { h: layout.add.h - 4, ..layout.add };
                rounded(field, theme.muted, 8);
                rounded(field.inset(1), theme.surface, 7);
            } else {
                let y = baseline(&layout.add, 14);
                text("+  Add by ID", TEXT, 14, theme.ink, layout.add.x + 10, y);
            }
            self.paint_drop_area(&layout);
        }
        self.paint_footer(&layout.footer);
    }

    fn paint_header(&self, layout: &Layout, w: i32) {
        let theme = &self.theme;
        let icon = layout.settings;
        if self.settings_open {
            text_right("Done", BOLD, 13, theme.ink, w - MARGIN, 26);
        } else if let Some(gear) = self.gear.borrow_mut().as_mut() {
            gear.draw(icon.x + icon.w - 26, icon.y + 6, 18, 18);
        }
        let name = if self.settings_open { "Settings" } else { &self.config.name };
        let name = fit(name, TEXT, 13, icon.x - MARGIN - 8);
        text(&name, TEXT, 13, theme.muted, MARGIN, 26);

        text(&self.config.id.to_string(), MONO, 20, theme.ink, MARGIN, 54);
        let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
        let label = if copied { "Copied" } else { "Copy" };
        text_right(label, TEXT, 12, theme.muted, w - MARGIN, 53);
    }

    fn paint_settings(&self, layout: &Layout) {
        let theme = &self.theme;
        let folder = layout.folder;
        text("Save received files in", TEXT, 13, theme.muted, folder.x, folder.y - 9);
        rounded(folder, theme.line, 9);
        rounded(folder.inset(1), theme.surface, 8);
        let y = baseline(&folder, 14);
        let right = folder.x + folder.w - 12;
        let button = text_right("Change", BOLD, 13, theme.ink, right, y);
        let path = fit(&self.short_folder(), TEXT, 14, folder.w - 36 - button);
        text(&path, TEXT, 14, theme.ink, folder.x + 12, y);

        let internet = layout.internet;
        let on = self.config.internet;
        text("Reach devices anywhere", TEXT, 14, theme.ink, internet.x, internet.y + 16);
        let line = "Uses the internet. Off keeps to this network";
        text(line, TEXT, 12, theme.muted, internet.x, internet.y + 34);
        switch(internet.x + internet.w - 38, internet.y + 3, on, theme);

        let top = internet.y + internet.h + 30;
        text("Can send files here", TEXT, 13, theme.muted, folder.x, top);
        for (n, row) in layout.allowed.iter().enumerate() {
            let (_, name) = &self.allowed[self.first_allowed + n];
            let y = baseline(row, 14);
            let button = text_right("Remove", TEXT, 13, theme.muted, row.x + row.w, y);
            text(&fit(name, TEXT, 14, row.w - button - 16), TEXT, 14, theme.ink, row.x, y);
        }
        if self.allowed.is_empty() {
            let line = "Nobody yet. New devices ask you first.";
            text(line, TEXT, 13, theme.ink, folder.x, top + 26);
        }
    }

    /// The download folder, with `~` for the home folder.
    fn short_folder(&self) -> String {
        let folder = &self.config.downloads;
        let home = std::env::home_dir();
        match home.and_then(|home| folder.strip_prefix(home).ok().map(|rest| rest.to_owned())) {
            Some(rest) => std::path::Path::new("~").join(rest).display().to_string(),
            None => folder.display().to_string(),
        }
    }

    fn paint_row(&self, index: usize, row: &Area) {
        let theme = &self.theme;
        let hovered = self.hovered == Some(index);
        let box_ = Area { h: row.h - 4, ..*row };
        let y = baseline(&box_, 14);
        let left = row.x + 30;
        let right = row.x + row.w - 12;
        match &self.rows[index] {
            Row::Heading => {
                text("On this network", TEXT, 12, theme.muted, row.x, row.y + row.h - 9);
            }
            Row::Nearby { label, .. } => {
                if hovered {
                    rounded(box_, theme.line, 8);
                }
                draw::draw_circle_fill(row.x + 11, box_.y + box_.h / 2 - 4, 9, theme.good);
                let button = text_right("Add", BOLD, 13, theme.ink, right, y);
                let name = fit(label, TEXT, 14, right - button - 12 - left);
                text(&name, TEXT, 14, theme.ink, left, y);
            }
            Row::Saved { device, label, reach } => {
                let selected = Some(device.id) == self.selected;
                let (ink, back) = match (selected, hovered) {
                    (true, _) => (theme.back, theme.ink),
                    (false, true) => (theme.ink, theme.line),
                    (false, false) => (theme.ink, theme.back),
                };
                if selected || hovered {
                    rounded(box_, back, 8);
                }
                // Filled when online, a ring when not.
                let middle = box_.y + box_.h / 2;
                let online = *reach != Reach::Offline;
                let dot = if online { theme.good } else { theme.muted };
                draw::draw_circle_fill(row.x + 11, middle - 4, 9, dot);
                if !online {
                    draw::draw_circle_fill(row.x + 13, middle - 2, 5, back);
                }
                let mut end = right;
                if hovered {
                    draw::set_draw_color(ink);
                    draw::set_line_style(draw::LineStyle::Solid, 1);
                    draw::draw_line(end - 8, middle - 4, end, middle + 4);
                    draw::draw_line(end - 8, middle + 4, end, middle - 4);
                    end -= 18;
                } else if *reach == Reach::Internet {
                    let color = if selected { theme.line } else { theme.muted };
                    end -= text_right("internet", TEXT, 12, color, end, y) + 12;
                }
                text(&fit(label, TEXT, 14, end - left), TEXT, 14, ink, left, y);
            }
        }
    }

    fn paint_drop_area(&self, layout: &Layout) {
        let theme = &self.theme;
        let area = layout.drop;
        let question = self.questions.front();
        let dragging = self.dragging && question.is_none() && self.device().is_some();
        // Stands out while it wants something from you.
        let strong = dragging || question.is_some();
        rounded(area, if strong { theme.ink } else { theme.line }, 12);
        rounded(area.inset(if strong { 2 } else { 1 }), theme.surface, 11);

        if let Some(question) = question {
            self.paint_question(question, layout);
        } else if dragging && let Some(device) = self.device() {
            let title = fit(&format!("Send to {}", device.name), BOLD, 17, area.w - 32);
            centered(&title, BOLD, 17, theme.ink, &area, area.y + area.h / 2 + 6);
        } else if let Some(asking) = &self.asking {
            self.paint_waiting(&asking.name, asking.shown, layout);
        } else if let Some(sending) = &self.sending {
            if sending.started.is_some() && !sending.waiting {
                self.paint_sending(sending, layout);
            } else {
                self.paint_waiting(&sending.device, sending.waiting, layout);
            }
        } else if let Some(outcome) = &self.outcome {
            let color = match outcome.kind {
                OutcomeKind::Sent => theme.good_text,
                OutcomeKind::Cancelled => theme.ink,
                OutcomeKind::Failed => theme.bad,
            };
            // The bar a transfer filled stays, full, until the next one.
            let bar = outcome.kind == OutcomeKind::Sent;
            let top = self.paint_message(&outcome.title, color, &outcome.detail, &area, bar);
            if bar {
                progress_bar(bar_in(&area, top - 40), 1.0, theme);
            }
        } else if let Some(device) = self.device() {
            let detail = format!("to send them to {}\nor click to choose", device.name);
            self.paint_message("Drop files here", theme.ink, &detail, &area, false);
        } else if self.has_nearby() {
            let detail = "Choose one from the list above. It'll be asked for permission.";
            self.paint_message("Add a device", theme.ink, detail, &area, false);
        } else {
            let detail = "Open QuickFS on another device on this network, or add one by its ID";
            self.paint_message("Looking for devices", theme.ink, detail, &area, false);
        }
    }

    /// A title with some text below it, in the middle of the area, or a bit
    /// lower with `room_above`. Returns the baseline of the title.
    fn paint_message(
        &self,
        title: &str,
        color: fltk::enums::Color,
        detail: &str,
        area: &Area,
        room_above: bool,
    ) -> i32 {
        let width = area.w - 32;
        let lines: Vec<_> =
            detail.split('\n').flat_map(|line| wrap(line, TEXT, 13, width)).collect();
        let mut top = area.y + area.h / 2 - lines.len() as i32 * 9;
        if room_above {
            top += 16;
        }
        centered(&fit(title, BOLD, 17, width), BOLD, 17, color, area, top);
        for (n, line) in lines.iter().enumerate() {
            centered(line, TEXT, 13, self.theme.ink, area, top + 24 + n as i32 * 18);
        }
        top
    }

    fn paint_question(&self, question: &Question, layout: &Layout) {
        let theme = &self.theme;
        let area = layout.drop;
        let middle = area.y + (area.h - 42) / 2;
        let name = fit(&question.name, BOLD, 17, area.w - 32);
        centered(&name, BOLD, 17, theme.ink, &area, middle - 14);
        centered("wants to send you files. Allow it?", TEXT, 13, theme.ink, &area, middle + 8);
        let id = format!("ID {}", question.id);
        centered(&id, TEXT, 12, theme.muted, &area, middle + 28);
        button("No", &layout.buttons[0], false, theme);
        button("Yes", &layout.buttons[1], true, theme);
    }

    /// Until the other device is reached, or while its owner is being asked.
    fn paint_waiting(&self, name: &str, asked: bool, layout: &Layout) {
        let theme = &self.theme;
        let area = Area { h: layout.drop.h - 42, ..layout.drop };
        if asked {
            let title = format!("Waiting for {name}");
            self.paint_message(&title, theme.ink, "Choose Yes on that device", &area, false);
        } else {
            self.paint_message("Connecting", theme.ink, &format!("to {name}"), &area, false);
        }
        button("Cancel", &layout.button, false, theme);
    }

    fn paint_sending(&self, sending: &Sending, layout: &Layout) {
        let theme = &self.theme;
        let area = layout.drop;
        let middle = area.y + (area.h - 42) / 2;
        let width = area.w - 32;
        let part = sending.done as f64 / sending.total.max(1) as f64;

        let device = fit(&format!(" to {}", sending.device), TEXT, 13, width / 2);
        let name = sending.file.rsplit('/').next().unwrap_or_default();
        let name = fit(name, TEXT, 13, width - draw::width(&device) as i32);
        centered(&(name + &device), TEXT, 13, theme.ink, &area, middle - 18);

        let bar = bar_in(&area, middle - 4);
        progress_bar(bar, part, theme);
        let y = bar.y + bar.h + 20;
        let percent = format!("{}%", (part * 100.0) as u32);
        text(&percent, BOLD, 13, theme.ink, bar.x, y);
        text_right(&self.pace(sending), TEXT, 13, theme.muted, bar.x + bar.w, y);
        button("Cancel", &layout.button, false, theme);
    }

    /// "112 MB/s, 3 min left"
    fn pace(&self, sending: &Sending) -> String {
        let seconds = sending.started.map_or(0.0, |t| t.elapsed().as_secs_f64());
        if seconds < 1.0 {
            return format!("{} of {}", human_bytes(sending.done), human_bytes(sending.total));
        }
        let speed = sending.done as f64 / seconds;
        let left = ((sending.total - sending.done) as f64 / speed.max(1.0)) as u64;
        let left = match left {
            0..60 => format!("{left} sec left"),
            60..3600 => format!("{} min left", left.div_ceil(60)),
            _ => format!("{:.1} h left", left as f64 / 3600.0),
        };
        let more = match self.waiting.len() {
            0 => String::new(),
            n => format!(", {n} waiting"),
        };
        format!("{}/s, {left}{more}", human_bytes(speed as u64))
    }

    fn paint_footer(&self, area: &Area) {
        let theme = &self.theme;
        let y = area.y + 21;
        if !self.incoming.is_empty() {
            // Several at once share one bar.
            let sum = |of: fn(&crate::state::Incoming) -> u64| -> u64 {
                self.incoming.values().map(of).fold(0, u64::saturating_add)
            };
            let part = sum(|i| i.done) as f64 / sum(|i| i.total).max(1) as f64;
            let line = match self.incoming.values().next() {
                Some(only) if self.incoming.len() == 1 => format!("Receiving from {}", only.from),
                _ => format!("Receiving {} transfers", self.incoming.len()),
            };
            let percent = format!("{}%", (part.min(1.0) * 100.0) as u32);
            let button = text_right(&percent, BOLD, 13, theme.ink, area.x + area.w, y);
            let line = fit(&line, TEXT, 13, area.w - button - 12);
            text(&line, TEXT, 13, theme.ink, area.x, y);
            progress_bar(Area { x: area.x, y: y + 9, w: area.w, h: 8 }, part, theme);
        } else if let Some(notice) = &self.notice {
            let mut width = area.w;
            if let Some((label, _)) = &notice.action {
                width -= text_right(label, BOLD, 13, theme.ink, area.x + area.w, y + 8) + 12;
            }
            let color = if notice.failed { theme.bad } else { theme.muted };
            text(&fit(&notice.text, TEXT, 13, width), TEXT, 13, color, area.x, y + 8);
        }
    }
}

fn bar_in(area: &Area, y: i32) -> Area {
    Area { x: area.x + 16, y, w: area.w - 32, h: 14 }
}
