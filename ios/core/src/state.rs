//! What the app shows, in a form that Swift can read.

use quickfs::client::Status;
use quickfs::config;
use quickfs::human_bytes;
use quickfs::id::DeviceId;
use quickfs::model::{Action, Entry, Model, NodeKind, OutcomeKind, Reach, Row};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    id: String,
    name: String,
    internet: bool,
    /// Empty if there is none.
    server: String,
    server_line: String,
    server_state: &'static str,
    /// The user has to allow it before devices on this network can be found.
    is_blind: bool,
    /// In the order they should be shown.
    devices: Vec<Device>,
    /// The device files are sent to.
    selected: Option<Selected>,
    allowed: Vec<Named>,
    nodes: Vec<Node>,
    network_line: String,
    question: Option<Question>,
    asking: Option<Asking>,
    sending: Option<Sending>,
    /// How many times something is still to be sent, including right now.
    jobs: usize,
    outcome: Option<Outcome>,
    receiving: Option<Receiving>,
    notice: Option<Notice>,
    /// What was wrong with the command.
    error: Option<String>,
}

#[derive(Serialize)]
struct Device {
    id: String,
    name: String,
    /// Where it is listed: `saved`, or what it was found on.
    section: &'static str,
    online: bool,
    detail: &'static str,
}

#[derive(Serialize)]
struct Selected {
    id: String,
    name: String,
    /// Files that wait for it on the server.
    pending: Vec<Pending>,
}

#[derive(Serialize)]
struct Pending {
    letter: String,
    what: String,
    size: String,
}

#[derive(Serialize)]
struct Named {
    id: String,
    name: String,
}

#[derive(Serialize)]
struct Node {
    id: Option<String>,
    name: String,
    detail: String,
    kind: &'static str,
    online: bool,
    nearby: bool,
    linked: bool,
    saved: bool,
}

#[derive(Serialize)]
struct Question {
    id: String,
    name: String,
}

#[derive(Serialize)]
struct Asking {
    name: String,
    shown: bool,
}

#[derive(Serialize)]
struct Sending {
    device: String,
    /// Only once something is on the way.
    file: Option<String>,
    part: f64,
    pace: String,
    waiting: bool,
    posting: bool,
}

#[derive(Serialize)]
struct Outcome {
    title: String,
    detail: String,
    kind: &'static str,
}

#[derive(Serialize)]
struct Receiving {
    line: String,
    part: f64,
}

#[derive(Serialize)]
struct Notice {
    text: String,
    failed: bool,
    /// The last file that arrived.
    path: Option<String>,
    undo: bool,
}

/// Who may send files here.
pub fn allowed(model: &Model) -> impl Iterator<Item = (DeviceId, &Entry)> {
    model.entries.iter().filter_map(|entry| match entry {
        Entry::Allowed(id, _) => Some((*id, entry)),
        _ => None,
    })
}

impl State {
    pub fn of(model: &Model, error: Option<String>) -> Self {
        let mut section = "saved";
        let device = |row: &Row| match row {
            Row::Heading(title) => {
                section = title;
                None
            }
            Row::Saved { device, label, reach, pending } => Some(Device {
                id: device.id.to_string(),
                name: label.clone(),
                section,
                online: *reach != Reach::Offline,
                detail: match reach {
                    _ if *pending => "pending…",
                    Reach::Internet => "internet",
                    Reach::Server => "server",
                    Reach::Nearby | Reach::Offline => "",
                },
            }),
            Row::Found { device, label } => Some(Device {
                id: device.id.to_string(),
                name: label.clone(),
                section,
                online: true,
                detail: "",
            }),
        };
        let devices = model.rows.iter().filter_map(device).collect();
        let selected = model.device().map(|device| Selected {
            id: device.id.to_string(),
            name: device.name.clone(),
            pending: model
                .pending_here()
                .map(|pending| Pending {
                    letter: config::hex(&pending.letter.0),
                    what: pending.what.clone(),
                    size: human_bytes(pending.bytes),
                })
                .collect(),
        });
        let allowed = allowed(model).filter_map(|(id, entry)| match entry {
            Entry::Allowed(_, name) => Some(Named { id: id.to_string(), name: name.clone() }),
            _ => None,
        });
        let nodes = model.nodes.iter().map(|node| Node {
            id: node.id.map(|id| id.to_string()),
            name: node.name.clone(),
            detail: node.detail.clone(),
            kind: match node.kind {
                NodeKind::Me => "me",
                NodeKind::Server => "server",
                NodeKind::Other => "other",
            },
            online: node.online,
            nearby: node.nearby,
            linked: node.linked,
            saved: node.saved,
        });
        let question = model.questions.front();
        let sending = model.sending.as_ref().map(|sending| {
            let under_way = sending.started.is_some() && !sending.waiting;
            let name = || sending.file.rsplit('/').next().unwrap_or_default().to_string();
            Sending {
                device: sending.device.clone(),
                file: under_way.then(name),
                part: sending.done as f64 / sending.total.max(1) as f64,
                pace: if under_way { model.pace(sending) } else { String::new() },
                waiting: sending.waiting,
                posting: sending.posting,
            }
        });
        Self {
            id: model.config.id.to_string(),
            name: model.config.current_name(),
            internet: model.config.internet,
            server: match &model.config.server {
                Some(server) => server.address.clone(),
                None => String::new(),
            },
            server_line: model.server_line(),
            server_state: match &model.server {
                _ if model.config.server.is_none() => "none",
                Status::Connected(_) => "connected",
                Status::Refused | Status::Failed(_) => "failed",
                Status::Off | Status::Connecting | Status::Waiting => "waiting",
            },
            is_blind: model.network.is_denied(),
            devices,
            selected,
            allowed: allowed.collect(),
            nodes: nodes.collect(),
            network_line: model.network_line(),
            question: question.map(|question| Question {
                id: question.id.to_string(),
                name: question.name.clone(),
            }),
            asking: model
                .asking
                .as_ref()
                .map(|asking| Asking { name: asking.name.clone(), shown: asking.shown }),
            sending,
            jobs: model.jobs_left(),
            outcome: model.outcome.as_ref().map(|outcome| Outcome {
                title: outcome.title.clone(),
                detail: outcome.detail.clone(),
                kind: match outcome.kind {
                    OutcomeKind::Sent => "sent",
                    OutcomeKind::Pending => "pending",
                    OutcomeKind::Cancelled => "cancelled",
                    OutcomeKind::Failed => "failed",
                },
            }),
            receiving: model.receiving().map(|(line, part)| Receiving { line, part }),
            notice: model.notice.as_ref().map(|notice| Notice {
                text: notice.text.clone(),
                failed: notice.failed,
                path: match &notice.action {
                    Some((_, Action::Reveal(path))) => Some(path.to_string_lossy().into_owned()),
                    _ => None,
                },
                undo: matches!(notice.action, Some((_, Action::Restore(_)))),
            }),
            error,
        }
    }
}
