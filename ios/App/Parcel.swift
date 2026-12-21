import Foundation

/// Files to send, and what to do once they aren't needed anymore.
struct Parcel {
    private(set) var files: [URL] = []
    private var copies: [URL] = []
    /// Files of other apps that this one asked to see.
    private var opened: [URL] = []

    var isEmpty: Bool { files.isEmpty }

    /// `clip.mov`, or `clip.mov and 2 more`.
    var title: String {
        let first = files.first?.lastPathComponent ?? ""
        return files.count > 1 ? "\(first) and \(files.count - 1) more" : first
    }

    /// Adds a file or folder that belongs to someone else.
    func adding(_ file: URL) -> Parcel {
        var parcel = self
        parcel.files.append(file)
        if file.startAccessingSecurityScopedResource() {
            parcel.opened.append(file)
        }
        // Apps that can't share their files hand over a copy instead.
        if file.deletingLastPathComponent().lastPathComponent.hasSuffix("Inbox") {
            parcel.copies.append(file)
        }
        return parcel
    }

    /// Adds a copy that only exists for this.
    func adding(copy: URL) -> Parcel {
        var parcel = self
        parcel.files.append(copy)
        parcel.copies.append(copy.deletingLastPathComponent())
        return parcel
    }

    /// Makes sure that all files are on this iPhone, and not just in iCloud.
    func fetched() async throws -> Parcel {
        let files = files
        try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
            DispatchQueue.global(qos: .userInitiated).async {
                var problem: NSError?
                for file in files where problem == nil {
                    NSFileCoordinator().coordinate(
                        readingItemAt: file, options: .withoutChanges, error: &problem) { _ in }
                }
                if let problem { done.resume(throwing: problem) } else { done.resume() }
            }
        }
        return self
    }

    func discard() {
        opened.forEach { $0.stopAccessingSecurityScopedResource() }
        copies.forEach { try? FileManager.default.removeItem(at: $0) }
    }

    // MARK: Copies

    private static let folder = FileManager.default.temporaryDirectory.appending(path: "Sending")

    /// Copies a file that is about to disappear. That takes no space, as both
    /// share it.
    static func keep(_ file: URL, as name: String) throws -> URL {
        let folder = folder.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let copy = folder.appending(path: name.replacingOccurrences(of: "/", with: "-"))
        try FileManager.default.copyItem(at: file, to: copy)
        return copy
    }

    /// Removes what is left if the app was stopped while it was sending.
    static func clean() {
        try? FileManager.default.removeItem(at: folder)
        try? FileManager.default.removeItem(at: Core.received.appending(path: "Inbox"))
    }
}
