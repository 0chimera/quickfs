//! Where things are in the window, and what they look like.

use crate::draw::*;
use crate::state::{App, Entry, Field, NodeKind, OutcomeKind, Page, Question, Reach, Row, Sending};
use fltk::draw;
use fltk::prelude::*;
use quickfs::client::Status;
use quickfs::config::Role;
use quickfs::human_bytes;
use quickfs::letters::LetterId;
use quickfs::receive::Wants;

pub const WIDTH: i32 = 320;
pub const HEIGHT: i32 = 500;
const MARGIN: i32 = 14;
const HEADER: i32 = 72;
const ROW: i32 = 36;
const FOOTER: i32 = 50;
/// The drop area never gets smaller than this, however long the list is.
const MIN_DROP: i32 = 156;
/// A line in the list of settings, and one about files that are pending.
const LINE: i32 = 30;
const PENDING_LINE: i32 = 24;

/// What is under the pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Nothing,
    Settings,
    Network,
    Node(usize),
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
    Role(Role),
    Server,
    RemoveEntry(usize),
    TakeBack(LetterId),
}

pub struct Layout {
    settings: Area,
    network: Area,
    id: Area,
    /// Visible rows, starting with `App::first_row`.
    pub rows: Vec<Area>,
    pub add: Area,
    drop: Area,
    /// Bottom of the drop area: one button, or two next to each other.
    button: Area,
    buttons: [Area; 2],
    footer: Area,
    /// Files that wait for the selected device, above the footer.
    pending: Vec<Area>,
    folder: Area,
    /// Client and server.
    roles: [Area; 2],
    internet: Area,
    pub server: Area,
    /// Visible lines of the list on the settings page.
    pub entries: Vec<Area>,
    /// Where devices are in the picture of the network, and how big.
    nodes: Vec<(i32, i32)>,
    radius: i32,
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

        let lines = self.pending_here().count().min(if drop.h > 220 { 4 } else { 2 });
        let pending_top = drop.y + drop.h - 8 - lines as i32 * PENDING_LINE;
        let pending = |n: usize| Area {
            x: drop.x + 14,
            y: pending_top + n as i32 * PENDING_LINE,
            w: drop.w - 28,
            h: PENDING_LINE,
        };

        // A server has no choice about the internet, but more to explain.
        let (server, entries_top) = match self.config.role {
            Role::Client => (HEADER + 186, HEADER + 238),
            Role::Server => (HEADER + 136, HEADER + 224),
        };
        let room = ((h - FOOTER - entries_top) / LINE).max(1) as usize;
        let entries = (self.entries.len() - self.first_entry).min(room);
        let role = |n| Area { x: w - MARGIN - 136 + n * 68, y: HEADER + 76, w: 68, h: 30 };
        let (nodes, radius) = self.place_nodes(w, h);
        Layout {
            settings: Area { x: w - MARGIN - 26, y: 8, w: 34, h: 30 },
            network: Area { x: w - MARGIN - 58, y: 8, w: 32, h: 30 },
            id: Area { x: 0, y: 34, w, h: 28 },
            rows: (0..visible).map(row).collect(),
            add,
            drop,
            button: button(middle - 42, 84),
            buttons: [button(middle - 100, 94), button(middle + 6, 94)],
            footer: Area { x: MARGIN, y: h - FOOTER, w: inner, h: FOOTER },
            pending: (0..lines).map(pending).collect(),
            folder: Area { x: MARGIN, y: HEADER + 24, w: inner, h: 42 },
            roles: [role(0), role(1)],
            internet: Area { x: MARGIN, y: HEADER + 116, w: inner, h: 42 },
            server: Area { x: MARGIN, y: server, w: inner, h: 42 },
            entries: (0..entries)
                .map(|n| Area { x: MARGIN, y: entries_top + n as i32 * LINE, w: inner, h: LINE })
                .collect(),
            nodes,
            radius,
        }
    }

    /// Spreads devices around the one in the middle.
    fn place_nodes(&self, w: i32, h: i32) -> (Vec<(i32, i32)>, i32) {
        // More don't fit.
        let (many, max) = if h < 460 { (3, 8) } else { (7, 14) };
        let around = (self.nodes.len() - 1).min(max);
        let radius = if around > many { 13 } else { 21 };
        let (top, bottom) = (HEADER + 12 + radius, h - FOOTER - 44 - radius - 32);
        let middle = (w / 2, (top + bottom) / 2);
        let (across, down) = ((w / 2 - MARGIN - 44) as f64, (bottom - top) as f64 / 2.0);
        let mut places = vec![middle];
        places.extend((0..around).map(|n| {
            let angle = (n as f64 / around as f64 - 0.25) * std::f64::consts::TAU;
            (middle.0 + (across * angle.cos()) as i32, middle.1 + (down * angle.sin()) as i32)
        }));
        (places, radius)
    }

    pub fn hit(&self, layout: &Layout, point: (i32, i32)) -> Hit {
        let row_at = |rows: &[Area]| rows.iter().position(|row| row.holds(point));
        // Where the × or the word on the right of a row is.
        let at_the_end = |row: &Area, width| point.0 > row.x + row.w - width;
        if layout.settings.holds(point) {
            return Hit::Settings;
        }
        if self.page == Page::Devices && layout.network.holds(point) {
            return Hit::Network;
        }
        if layout.id.holds(point) {
            return Hit::CopyId;
        }
        if layout.footer.holds(point) {
            let clickable = self.incoming.is_empty()
                && self.notice.as_ref().is_some_and(|notice| notice.action.is_some());
            return if clickable { Hit::Notice } else { Hit::Nothing };
        }
        if self.page == Page::Settings {
            let role = layout.roles.iter().position(|area| area.holds(point));
            return match row_at(&layout.entries) {
                Some(n) if at_the_end(&layout.entries[n], 70) => {
                    let index = self.first_entry + n;
                    match self.entries[index] {
                        Entry::Allowed(..) | Entry::Member(..) => Hit::RemoveEntry(index),
                        _ => Hit::Nothing,
                    }
                }
                _ if role.is_some() => Hit::Role([Role::Client, Role::Server][role.unwrap()]),
                _ if layout.folder.holds(point) => Hit::Folder,
                _ if layout.server.holds(point) => Hit::Server,
                _ if self.config.role == Role::Client && layout.internet.holds(point) => {
                    Hit::Internet
                }
                _ => Hit::Nothing,
            };
        }
        if self.page == Page::Network {
            let near = |(x, y): &(i32, i32)| {
                let (x, y, reach) = (point.0 - x, point.1 - y, layout.radius + 4);
                x * x + y * y <= reach * reach
            };
            return match layout.nodes.iter().position(near) {
                // Only devices that can be selected or added lead somewhere.
                Some(n) if self.nodes[n].saved => Hit::Node(n),
                Some(n) if self.nodes[n].online && self.nodes[n].id != Some(self.config.id) => {
                    Hit::Node(n)
                }
                _ => Hit::Nothing,
            };
        }
        if let Some(n) = row_at(&layout.rows) {
            let index = self.first_row + n;
            return match &self.rows[index] {
                Row::Heading(_) => Hit::Nothing,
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
        for (line, pending) in layout.pending.iter().zip(self.pending_here()) {
            // All the way to the edge, as the × is small.
            if (Area { w: line.w + 14, ..*line }).holds(point) {
                let end = at_the_end(line, 26);
                return if end { Hit::TakeBack(pending.letter) } else { Hit::Nothing };
            }
        }
        if self.device().is_some() { Hit::Drop } else { Hit::Nothing }
    }

    pub fn paint(&self, w: i32, h: i32) {
        let theme = &self.theme;
        let layout = self.layout(w, h);
        fill(Area { x: 0, y: 0, w, h }, theme.back);
        self.paint_header(&layout, w);
        match self.page {
            Page::Settings => self.paint_settings(&layout),
            Page::Network => self.paint_network(&layout, w),
            Page::Devices => {
                for (n, row) in layout.rows.iter().enumerate() {
                    self.paint_row(self.first_row + n, row);
                }
                if self.editing == Some(Field::DeviceId) {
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
        }
        self.paint_footer(&layout.footer);
    }

    fn paint_header(&self, layout: &Layout, w: i32) {
        let theme = &self.theme;
        if self.page != Page::Devices {
            text_right("Done", BOLD, 13, theme.ink, w - MARGIN, 26);
        } else {
            for (icon, area) in [(&self.graph, layout.network), (&self.gear, layout.settings)] {
                if let Some(icon) = icon.borrow_mut().as_mut() {
                    icon.draw(area.x + area.w - 26, area.y + 6, 18, 18);
                }
            }
        }
        let name = match self.page {
            Page::Devices => &self.config.name,
            Page::Settings => "Settings",
            Page::Network => "Network",
        };
        let name = fit(name, TEXT, 13, layout.network.x - MARGIN - 8);
        text(&name, TEXT, 13, theme.muted, MARGIN, 26);

        text(&self.config.id.to_string(), MONO, 20, theme.ink, MARGIN, 54);
        text_right(self.copy_label(Hit::CopyId), TEXT, 12, theme.muted, w - MARGIN, 53);
    }

    fn copy_label(&self, hit: Hit) -> &'static str {
        match self.copied {
            Some((what, at)) if what == hit && at.elapsed().as_millis() < 1500 => "Copied",
            _ => "Copy",
        }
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

        let role = self.config.role;
        let y = baseline(&layout.roles[0], 14);
        text("This device is a", TEXT, 14, theme.ink, folder.x, y);
        choice(["Client", "Server"], &layout.roles, (role == Role::Server) as usize, theme);

        let server = layout.server;
        let title = server.y - 9;
        rounded(server, theme.line, 9);
        rounded(server.inset(1), theme.surface, 8);
        let y = baseline(&server, 14);
        match role {
            Role::Client => {
                let internet = layout.internet;
                let on = self.config.internet;
                text("Reach devices anywhere", TEXT, 14, theme.ink, internet.x, internet.y + 16);
                let line = match self.config.server {
                    Some(_) => "Through your server. Off keeps to this network",
                    None => "Uses the internet. Off keeps to this network",
                };
                text(line, TEXT, 12, theme.muted, internet.x, internet.y + 34);
                switch(internet.x + internet.w - 38, internet.y + 3, on, theme);

                text("Own server", TEXT, 13, theme.muted, server.x, title);
                let (status, color) = match &self.server {
                    _ if self.config.server.is_none() => ("Not used".to_string(), theme.muted),
                    Status::Off => ("Off".to_string(), theme.muted),
                    Status::Connecting => ("Connecting".to_string(), theme.muted),
                    Status::Waiting => ("Waiting for a yes there".to_string(), theme.muted),
                    Status::Refused => ("It said no".to_string(), theme.bad),
                    Status::Failed(reason) => (reason.clone(), theme.bad),
                    Status::Connected(name) => (format!("Connected to {name}"), theme.good_text),
                };
                let status = fit(&status, TEXT, 13, server.w - 90);
                text_right(&status, TEXT, 13, color, server.x + server.w, title);
                if self.editing != Some(Field::Server) {
                    let address = self.config.server.as_ref().map(|server| &server.address);
                    let label = if address.is_some() { "Change" } else { "Set" };
                    let button = text_right(label, BOLD, 13, theme.ink, right, y);
                    let color = if address.is_some() { theme.ink } else { theme.muted };
                    let address = address.map_or("None", |address| address.as_str());
                    let address = fit(address, TEXT, 14, server.w - 36 - button);
                    text(&address, TEXT, 14, color, server.x + 12, y);
                }
            }
            Role::Server => {
                text("On other devices, enter", TEXT, 13, theme.muted, server.x, title);
                let button =
                    text_right(self.copy_label(Hit::Server), BOLD, 13, theme.ink, right, y);
                let (address, public) = &self.address;
                let address = fit(address, TEXT, 14, server.w - 36 - button);
                text(&address, TEXT, 14, theme.ink, server.x + 12, y);
                let port = self.config.port;
                let note = if *public {
                    format!("Works from anywhere, as long as no firewall blocks TCP port {port}.")
                } else {
                    format!(
                        "Works in this network. From others, use its public address and forward TCP port {port}."
                    )
                };
                for (n, line) in wrap(&note, TEXT, 12, server.w).iter().enumerate() {
                    let y = server.y + server.h + 17 + n as i32 * 16;
                    text(line, TEXT, 12, theme.muted, server.x, y);
                }
            }
        }

        for (n, line) in layout.entries.iter().enumerate() {
            let y = baseline(line, 14);
            match &self.entries[self.first_entry + n] {
                Entry::Heading(title) => text(title, TEXT, 13, theme.muted, line.x, y),
                Entry::Empty(what) => text(what, TEXT, 13, theme.ink, line.x, y),
                Entry::Allowed(_, name) | Entry::Member(_, name) => {
                    let button = text_right("Remove", TEXT, 13, theme.muted, line.x + line.w, y);
                    let name = fit(name, TEXT, 14, line.w - button - 16);
                    text(&name, TEXT, 14, theme.ink, line.x, y);
                }
            }
        }
        // Shows that there is more to scroll to.
        let (shown, all) = (layout.entries.len() as i32, self.entries.len() as i32);
        if shown < all {
            let track =
                Area { x: folder.x + folder.w + 5, y: layout.entries[0].y, w: 4, h: shown * LINE };
            let y = track.y + track.h * self.first_entry as i32 / all;
            rounded(Area { y, h: track.h * shown / all, ..track }, theme.line, 2);
        }
    }

    /// Who is connected to whom.
    fn paint_network(&self, layout: &Layout, w: i32) {
        let theme = &self.theme;
        let (places, radius) = (&layout.nodes, layout.radius);
        let nodes = || self.nodes.iter().zip(places);
        let me = nodes().find(|(node, _)| node.id == Some(self.config.id)).map(|(_, at)| *at);
        for (node, place) in nodes().skip(1) {
            if node.linked {
                link(places[0], *place, node.online && self.nodes[0].online, theme);
            }
        }
        // These don't need anything in between.
        for (node, place) in nodes().filter(|(node, _)| node.nearby) {
            if let Some(me) = me
                && !(node.linked && me == places[0])
            {
                link(me, *place, true, theme);
            }
        }

        for (n, (node, place)) in nodes().enumerate() {
            let (back, ink) = match (node.kind, node.online) {
                (NodeKind::Me, _) => (theme.ink, theme.back),
                (_, true) => (theme.good, theme.surface),
                (_, false) => (theme.back, theme.muted),
            };
            // Keeps lines from touching.
            disc(*place, radius + 4, theme.back);
            if node.kind == NodeKind::Server {
                disc(*place, radius + 4, if node.online { back } else { theme.muted });
                disc(*place, radius + 2, theme.back);
            }
            disc(*place, radius, if node.online { back } else { theme.muted });
            disc(*place, radius - 1, back);
            let letter: String = node.name.chars().take(1).flat_map(char::to_uppercase).collect();
            let size = radius * 5 / 6;
            let around = Area { x: place.0 - 40, y: place.1 - radius, w: 80, h: 2 * radius };
            centered(&letter, BOLD, size, ink, &around, baseline(&around, size));

            let small = radius < 20;
            let label = Area { x: place.0 - 46, w: if small { 72 } else { 92 }, ..around };
            let label = Area { x: place.0 - label.w / 2, ..label };
            let y = place.1 + radius + if small { 13 } else { 17 };
            let name = fit(&node.name, TEXT, 12, label.w);
            let detail = match small && n > 0 {
                true => String::new(),
                false => fit(&node.detail, TEXT, 11, if n == 0 { 150 } else { label.w }),
            };
            // Lines may go through here.
            draw::set_font(TEXT, 12);
            let width = (draw::width(&name) as i32).max(draw::width(&detail) as i32) + 4;
            let top = place.1 + radius + 4;
            let bottom = if detail.is_empty() { y + 4 } else { y + 18 };
            fill(Area { x: place.0 - width / 2, y: top, w: width, h: bottom - top }, theme.back);
            centered(&name, TEXT, 12, theme.ink, &label, y);
            centered(&detail, TEXT, 11, theme.muted, &label, y + 14);
        }

        let hidden = self.nodes.len() - places.len();
        let line = match &self.server {
            _ if hidden > 0 => format!("And {hidden} more"),
            _ if self.nodes.len() == 1 => "Add a device, and it shows up here".into(),
            Status::Connected(_) => "Connected through your server".into(),
            Status::Off if self.config.internet => "Devices talk directly, without a server".into(),
            Status::Off => "Only devices on this network can be reached".into(),
            Status::Waiting => "Someone at the server has to say yes first".into(),
            Status::Refused => "The server said no".into(),
            Status::Connecting => "Connecting to the server".into(),
            Status::Failed(reason) => reason.clone(),
        };
        let area = Area { x: 0, y: 0, w, h: 0 };
        let line = fit(&line, TEXT, 12, w - 2 * MARGIN);
        centered(&line, TEXT, 12, theme.muted, &area, layout.footer.y - 6);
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
            Row::Heading(title) => {
                text(title, TEXT, 12, theme.muted, row.x, row.y + row.h - 9);
            }
            Row::Found { label, .. } => {
                if hovered {
                    rounded(box_, theme.line, 8);
                }
                draw::draw_circle_fill(row.x + 11, box_.y + box_.h / 2 - 4, 9, theme.good);
                let button = text_right("Add", BOLD, 13, theme.ink, right, y);
                let name = fit(label, TEXT, 14, right - button - 12 - left);
                text(&name, TEXT, 14, theme.ink, left, y);
            }
            Row::Saved { device, label, reach, pending } => {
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
                let how = match reach {
                    _ if *pending => "pending…",
                    Reach::Internet => "internet",
                    Reach::Server => "server",
                    Reach::Nearby | Reach::Offline => "",
                };
                let mut end = right;
                if hovered {
                    cross(end, middle, ink);
                    end -= 18;
                } else if !how.is_empty() {
                    let color = if selected { theme.line } else { theme.muted };
                    end -= text_right(how, TEXT, 12, color, end, y) + 12;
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
            return;
        }
        if question.is_some() || dragging || self.asking.is_some() {
            return;
        }
        // Pending files take the lower part.
        let area = Area { h: area.h - layout.pending.len() as i32 * PENDING_LINE, ..area };
        self.paint_pending(layout);
        if let Some(outcome) = &self.outcome {
            let color = match outcome.kind {
                OutcomeKind::Sent => theme.good_text,
                OutcomeKind::Pending | OutcomeKind::Cancelled => theme.ink,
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
        } else if self.found_any() {
            let detail = "Choose one from the list above. It'll be asked for permission.";
            self.paint_message("Add a device", theme.ink, detail, &area, false);
        } else {
            let detail = "Open QuickFS on another device on this network, or add one by its ID";
            self.paint_message("Looking for devices", theme.ink, detail, &area, false);
        }
    }

    /// Files that wait on the server for the selected device.
    fn paint_pending(&self, layout: &Layout) {
        let theme = &self.theme;
        let Some(first) = layout.pending.first() else { return };
        fill(Area { y: first.y - 6, h: 1, ..*first }, theme.line);
        let hidden = self.pending_here().count() - layout.pending.len();
        for (n, (line, pending)) in layout.pending.iter().zip(self.pending_here()).enumerate() {
            let y = baseline(line, 13);
            let right = line.x + line.w;
            cross(right, line.y + line.h / 2, theme.muted);
            let label = match hidden {
                1.. if n + 1 == layout.pending.len() => format!("pending…  +{hidden}"),
                _ => "pending…".into(),
            };
            let label = text_right(&label, TEXT, 13, theme.muted, right - 18, y);
            let what = fit(&pending.what, TEXT, 13, line.w - label - 30);
            text(&what, TEXT, 13, theme.ink, line.x, y);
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
        let wants = match question.wants {
            Wants::Send => "wants to send you files. Allow it?",
            Wants::Server => "wants to use this server. Allow it?",
        };
        centered(wants, TEXT, 13, theme.ink, &area, middle + 8);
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

        let device = match sending.posting {
            true => " to your server".into(),
            false => fit(&format!(" to {}", sending.device), TEXT, 13, width / 2),
        };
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

/// An × that ends at `right`.
fn cross(right: i32, middle: i32, color: fltk::enums::Color) {
    draw::set_draw_color(color);
    draw::set_line_style(draw::LineStyle::Solid, 1);
    draw::draw_line(right - 8, middle - 4, right, middle + 4);
    draw::draw_line(right - 8, middle + 4, right, middle - 4);
}
