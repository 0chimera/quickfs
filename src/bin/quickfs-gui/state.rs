//! What the window adds to the [`Model`]: which page is open, and what the
//! pointer and the text field are doing.

use crate::draw::Theme;
use crate::paint::{Hit, SWITCHES};
use crate::startup;
use crate::update::{self, News, Release};
use fltk::image::SvgImage;
use quickfs::model::{Action, Entry, Message, Model, Node, Notice, Row};
use quickfs::receive::Event;
use std::cell::RefCell;
use std::ops::Deref;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Devices,
    Settings,
    Network,
}

/// What the text field is for.
#[derive(Clone, Copy, PartialEq)]
pub enum Field {
    DeviceId,
    Server,
}

/// How far a newer version is.
#[derive(PartialEq)]
pub enum Update {
    None,
    Available(Release),
    /// In percent.
    Coming(u64),
    /// This program should be started instead, once nothing is running.
    Ready(PathBuf),
}

pub struct App {
    /// Changed through [`App::change`] only.
    model: Model,
    pub theme: Theme,
    pub gear: RefCell<Option<SvgImage>>,
    pub graph: RefCell<Option<SvgImage>>,

    /// Someone can change that elsewhere, so this is only up to date when the
    /// settings are opened.
    pub starts_with_system: bool,
    pub update: Update,
    pub page: Page,
    /// The first ones that aren't scrolled out of view.
    pub first_row: usize,
    pub first_line: usize,
    /// Row under the pointer.
    pub hovered: Option<usize>,
    /// The text field is open.
    pub editing: Option<Field>,
    pub dragging: bool,
    /// What was copied, and when.
    pub copied: Option<(Hit, Instant)>,
}

impl Deref for App {
    type Target = Model;

    fn deref(&self) -> &Model {
        &self.model
    }
}

impl App {
    pub fn new(model: Model) -> Self {
        let theme = Theme::system();
        Self {
            model,
            gear: RefCell::new(crate::draw::gear(theme.muted, 18)),
            graph: RefCell::new(crate::draw::graph(theme.muted, 18)),
            theme,
            page: Page::Devices,
            first_row: 0,
            first_line: 0,
            starts_with_system: startup::is_on(),
            update: Update::None,
            hovered: None,
            editing: None,
            dragging: false,
            copied: None,
        }
    }

    pub fn change<T>(&mut self, change: impl FnOnce(&mut Model) -> T) -> T {
        let rows = self.rows.len();
        let result = change(&mut self.model);
        if self.rows.len() != rows {
            self.hovered = None;
        }
        // The lists may have become shorter.
        self.first_row = self.first_row.min(self.rows.len().saturating_sub(1));
        self.first_line = self.first_line.min(self.lines() - 1);
        result
    }

    /// How long the list at the end of the settings is: some switches come first.
    pub fn lines(&self) -> usize {
        SWITCHES.len() + self.entries.len()
    }

    pub fn open_settings(&mut self) {
        self.starts_with_system = startup::is_on();
        self.page = Page::Settings;
    }

    pub fn toggle_startup(&mut self) {
        if let Err(e) = startup::switch(!self.starts_with_system) {
            self.change(|model| model.warn(e.to_string()));
        }
        self.starts_with_system = startup::is_on();
    }

    pub fn hear(&mut self, news: News) {
        self.update = match news {
            // Only one at a time.
            News::Found(_) if !matches!(self.update, Update::None | Update::Available(_)) => return,
            News::Found(release) => Update::Available(release),
            News::Progress(percent) => Update::Coming(percent),
            News::Installed(program) => {
                if self.busy() {
                    let text = "The update starts after this transfer".into();
                    self.change(|model| model.say(text));
                }
                Update::Ready(program)
            }
            News::Failed(reason, release) => {
                let action = Some(("Download", Action::Browse(update::PAGE)));
                let notice = Notice { text: reason, failed: true, action };
                self.change(|model| model.notice = Some(notice));
                Update::Available(release)
            }
        }
    }

    /// Handles a message. True if it needs an answer.
    pub fn receive(&mut self, message: Message) -> bool {
        let question = matches!(message, Message::Incoming(_, Event::Asked { .. }));
        self.change(|model| model.receive(message));
        if question {
            self.page = Page::Devices;
            self.editing = None;
        }
        question
    }

    /// Selects a saved device.
    pub fn select(&mut self, row: usize) {
        if let Some(Row::Saved { device, .. }) = self.rows.get(row) {
            let id = device.id;
            self.change(|model| model.select(id));
        }
    }

    /// Moves the selection, scrolling if needed. `visible` rows fit at once.
    pub fn select_next(&mut self, step: isize, visible: usize) {
        let saved = self.rows.iter().filter(|row| matches!(row, Row::Saved { .. })).count();
        let next = self.selected_row().unwrap_or(0).saturating_add_signed(step);
        let next = next.min(saved.saturating_sub(1));
        self.select(next);
        self.first_row = self.first_row.clamp((next + 1).saturating_sub(visible), next);
    }

    fn selected_row(&self) -> Option<usize> {
        self.rows.iter().position(
            |row| matches!(row, Row::Saved { device, .. } if Some(device.id) == self.selected),
        )
    }

    pub fn remove(&mut self, row: usize) {
        if let Some(Row::Saved { device, .. }) = self.rows.get(row) {
            let id = device.id;
            self.change(|model| model.remove(id));
        }
    }

    pub fn revoke(&mut self, index: usize) {
        let entry: Option<Entry> = self.entries.get(index).cloned();
        if let Some(entry) = entry {
            self.change(|model| model.revoke(&entry));
        }
    }

    /// Goes to a device in the picture of the network, or adds it.
    pub fn open_node(&mut self, index: usize) {
        let node: Option<Node> = self.nodes.get(index).cloned();
        if let Some(node) = node {
            self.page = Page::Devices;
            self.change(|model| model.open(&node));
            if let Some(row) = self.selected_row() {
                self.first_row = self.first_row.min(row);
            }
        }
    }
}
