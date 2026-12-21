/// What to show. See `core/src/state.rs`.
struct Snapshot: Decodable, Equatable {
    struct Device: Decodable, Equatable, Identifiable {
        let id, name, section: String
        let online: Bool
        let detail: String

        var isSaved: Bool { section == "saved" }
    }

    struct Selected: Decodable, Equatable {
        let id, name: String
        let pending: [Pending]
    }

    struct Pending: Decodable, Equatable, Identifiable {
        let letter, what, size: String

        var id: String { letter }
    }

    struct Named: Decodable, Equatable, Identifiable {
        let id, name: String
    }

    struct Node: Decodable, Equatable {
        enum Kind: String, Decodable { case me, server, other }

        let id: String?
        let name, detail: String
        let kind: Kind
        let online, nearby, linked, saved: Bool
    }

    struct Question: Decodable, Equatable {
        let id, name: String
    }

    struct Asking: Decodable, Equatable {
        let name: String
        let shown: Bool
    }

    struct Sending: Decodable, Equatable {
        let device: String
        let file: String?
        let part: Double
        let pace: String
        let waiting, posting: Bool
    }

    struct Outcome: Decodable, Equatable {
        enum Kind: String, Decodable { case sent, pending, cancelled, failed }

        let title, detail: String
        let kind: Kind
    }

    struct Receiving: Decodable, Equatable {
        let line: String
        let part: Double
    }

    struct Notice: Decodable, Equatable {
        let text: String
        let failed: Bool
        let path: String?
        let undo: Bool
    }

    enum ServerState: String, Decodable { case none, connected, failed, waiting }

    let id, name: String
    let internet: Bool
    let server, serverLine: String
    let serverState: ServerState
    let isBlind: Bool
    let devices: [Device]
    let selected: Selected?
    let allowed: [Named]
    let nodes: [Node]
    let networkLine: String
    let question: Question?
    let asking: Asking?
    let sending: Sending?
    let jobs: Int
    let outcome: Outcome?
    let receiving: Receiving?
    let notice: Notice?
    var error: String?
}
