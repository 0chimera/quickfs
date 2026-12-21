import Combine
import SwiftUI
import os

/// QuickFS itself, which is written in Rust and shared with the other systems.
/// This passes on what the user does, and publishes what to show.
@MainActor
final class Core: ObservableObject {
    @Published private(set) var state: Snapshot?
    /// Why QuickFS can't start.
    @Published private(set) var failure: String?
    /// Files that are being fetched, from iCloud for example.
    @Published private(set) var preparing: Preparation?
    /// Files from another app that still need a device to go to.
    @Published private(set) var staged: Parcel?

    /// Where received files go. The Files app shows it as "QuickFS".
    nonisolated static let received = URL.documentsDirectory

    private var quickfs: OpaquePointer?
    /// What is being sent, in order.
    private var underWay: [Parcel] = []
    private var background = UIBackgroundTaskIdentifier.invalid
    private var leaving: Task<Void, Never>?
    private var isPaused = false
    private var subscriptions: Set<AnyCancellable> = []

    init() {
        Parcel.clean()
        let folder = URL.applicationSupportDirectory.appending(path: "QuickFS")
        var error: UnsafeMutablePointer<CChar>?
        quickfs = quickfs_open(
            folder.path(percentEncoded: false),
            Self.received.path(percentEncoded: false),
            UIDevice.current.name,
            wake,
            // The app has one of these for as long as it runs.
            Unmanaged.passRetained(self).toOpaque(),
            &error)
        guard quickfs != nil else {
            failure = Self.take(error)
            return
        }
        refresh()

        // Notices changes that nothing tells about.
        Timer.publish(every: 1, on: .main, in: .common).autoconnect()
            .sink { [weak self] _ in self?.refresh() }
            .store(in: &subscriptions)
        let center = NotificationCenter.default
        center.publisher(for: UIApplication.didEnterBackgroundNotification)
            .sink { [weak self] _ in self?.enterBackground() }
            .store(in: &subscriptions)
        center.publisher(for: UIApplication.willEnterForegroundNotification)
            .sink { [weak self] _ in self?.enterForeground() }
            .store(in: &subscriptions)
    }

    // MARK: Talking to QuickFS

    private let isQueued = OSAllocatedUnfairLock(initialState: false)

    /// Called from any thread when there is something new.
    fileprivate nonisolated func wakeUp() {
        // One look is enough for everything that happened until then.
        let isLate = isQueued.withLock { isQueued in
            defer { isQueued = true }
            return isQueued
        }
        if isLate { return }
        DispatchQueue.main.async {
            self.isQueued.withLock { $0 = false }
            self.refresh()
        }
    }

    func refresh() {
        run("refresh")
    }

    /// Runs one of the commands in `core/src/lib.rs`. Returns what was wrong
    /// with it.
    @discardableResult
    func run(_ command: String, _ details: [String: Any] = [:]) -> String? {
        let command = details.merging(["do": command]) { $1 }
        guard let quickfs,
            let json = try? JSONSerialization.data(withJSONObject: command),
            let text = Self.take(quickfs_run(quickfs, String(decoding: json, as: UTF8.self)))
        else { return nil }
        do {
            let next = try JSONDecoder().decode(Snapshot.self, from: Data(text.utf8))
            show(next)
            return next.error
        } catch {
            return error.localizedDescription
        }
    }

    private func show(_ next: Snapshot) {
        if next.question != nil && next.question != state?.question {
            UINotificationFeedbackGenerator().notificationOccurred(.warning)
        }
        var shown = next
        shown.error = nil
        if shown != state { state = shown }
        while underWay.count > next.jobs {
            underWay.removeFirst().discard()
        }
        // A locked iPhone stops transfers.
        let isBusy = next.jobs > 0 || next.receiving != nil || preparing != nil
        if UIApplication.shared.isIdleTimerDisabled != isBusy {
            UIApplication.shared.isIdleTimerDisabled = isBusy
        }
    }

    private static func take(_ text: UnsafeMutablePointer<CChar>?) -> String? {
        defer { quickfs_free(text) }
        return text.map { String(cString: $0) }
    }

    // MARK: Sending

    /// Sends files to the selected device once they are ready.
    func send(_ prepare: @escaping () async throws -> Parcel) {
        guard preparing == nil else { return }
        let task = Task {
            do {
                let parcel = try await prepare()
                if Task.isCancelled {
                    parcel.discard()
                } else {
                    send(parcel)
                }
            } catch {
                if !Task.isCancelled { problem = error.localizedDescription }
            }
            if !Task.isCancelled { preparing = nil }
        }
        problem = nil
        preparing = Preparation(task: task)
    }

    /// Why files couldn't be fetched.
    @Published var problem: String?

    func cancelPreparing() {
        preparing?.task.cancel()
        preparing = nil
    }

    private func send(_ parcel: Parcel) {
        guard !parcel.isEmpty else { return }
        run("send", ["paths": parcel.files.map { $0.path(percentEncoded: false) }])
        underWay.append(parcel)
        refresh()
    }

    /// Takes a file from another app.
    func stage(_ file: URL) {
        guard file.isFileURL else { return }
        problem = nil
        staged = (staged ?? Parcel()).adding(file)
    }

    func sendStaged() {
        guard let parcel = staged else { return }
        staged = nil
        send { try await parcel.fetched() }
    }

    func dropStaged() {
        staged?.discard()
        staged = nil
    }

    // MARK: Leaving and coming back

    private func enterBackground() {
        guard background == .invalid else { return }
        background = UIApplication.shared.beginBackgroundTask { [weak self] in self?.pause() }
        guard background != .invalid else { return pause() }
        // iOS allows about 30 seconds, and ends apps that take any longer.
        leaving = Task { [weak self] in
            try? await Task.sleep(for: .seconds(25))
            if !Task.isCancelled { self?.pause() }
        }
    }

    /// iOS is about to freeze the app, so other devices shouldn't try to reach it.
    private func pause() {
        if !isPaused { run("pause") }
        isPaused = true
        stopBackgroundTask()
    }

    private func enterForeground() {
        stopBackgroundTask()
        if isPaused {
            isPaused = false
            run("resume")
        }
    }

    private func stopBackgroundTask() {
        leaving?.cancel()
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }
}

/// QuickFS can only call plain functions.
private func wake(_ core: UnsafeMutableRawPointer?) {
    guard let core else { return }
    Unmanaged<Core>.fromOpaque(core).takeUnretainedValue().wakeUp()
}

struct Preparation {
    let task: Task<Void, Never>
}
