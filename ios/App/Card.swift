import SwiftUI

/// The big card: where files are sent, and where questions show up.
struct Card: View {
    let state: Snapshot
    @EnvironmentObject private var core: Core
    @State private var isChoosingPhotos = false
    @State private var isChoosingFiles = false

    var body: some View {
        let isAsked = state.question != nil
        VStack(spacing: 16) { content }
            .padding(16)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.surface, in: .rect(cornerRadius: 16))
            .overlay {
                // Stands out while it wants something from you.
                RoundedRectangle(cornerRadius: 16)
                    .strokeBorder(isAsked ? Theme.ink : Theme.line, lineWidth: isAsked ? 2 : 1)
            }
            .sheet(isPresented: $isChoosingPhotos) {
                PhotoPicker { photos in
                    isChoosingPhotos = false
                    if !photos.isEmpty { core.send { try await PhotoPicker.fetch(photos) } }
                }
                .ignoresSafeArea()
            }
            .fileImporter(
                isPresented: $isChoosingFiles, allowedContentTypes: [.item, .folder],
                allowsMultipleSelection: true
            ) { result in
                switch result {
                case .success(let files):
                    let parcel = files.reduce(Parcel()) { $0.adding($1) }
                    core.send { try await parcel.fetched() }
                case .failure(let error): core.problem = error.localizedDescription
                }
            }
    }

    @ViewBuilder private var content: some View {
        if let question = state.question {
            message(question.name, "wants to send you files. Allow it?") {
                Text("ID \(question.id)").font(.footnote).foregroundStyle(Theme.muted)
            }
            HStack(spacing: 12) {
                Button("No") { core.run("answer", ["yes": false]) }.buttonStyle(FilledButton())
                Button("Yes") { core.run("answer", ["yes": true]) }
                    .buttonStyle(FilledButton(isStrong: true))
            }
        } else if let asking = state.asking {
            wait(for: asking.name, isAsked: asking.shown) { core.run("cancelAsking") }
        } else if core.preparing != nil {
            message("Getting the files", "Some may have to come from iCloud first") { ProgressView() }
            Button("Cancel") { core.cancelPreparing() }.buttonStyle(FilledButton())
        } else if let sending = state.sending {
            if let file = sending.file {
                progress(sending, file)
            } else {
                wait(for: sending.device, isAsked: sending.waiting) { core.run("cancelSending") }
            }
        } else {
            if let staged = core.staged {
                message(
                    "Send \(staged.title)?",
                    state.selected.map { "to \($0.name). Another device can be chosen above." }
                        ?? "Add a device first."
                ) {}
            } else if let problem = core.problem {
                message("That didn't work", problem, color: Theme.bad) {}
            } else if let outcome = state.outcome {
                result(outcome)
            } else if let device = state.selected {
                message("Send to \(device.name)", "Choose what to send") {}
            } else if state.devices.isEmpty && state.isBlind {
                message(
                    "Can't look for devices",
                    "Allow QuickFS to use your local network. Devices can still be added by their ID.") {}
                Button("Open Settings") {
                    UIApplication.shared.open(URL(string: UIApplication.openSettingsURLString)!)
                }
                .buttonStyle(FilledButton())
            } else if state.devices.isEmpty {
                message(
                    "Looking for devices",
                    "Open QuickFS on another device on this network, or add one by its ID") {}
            } else {
                message("Add a device", "Choose one from the list above. It'll be asked for permission.") {}
            }
            if let staged = core.staged {
                HStack(spacing: 12) {
                    Button("Cancel") { core.dropStaged() }.buttonStyle(FilledButton())
                    Button("Send") { core.sendStaged() }
                        .buttonStyle(FilledButton(isStrong: true))
                        .disabled(state.selected == nil)
                        .opacity(state.selected == nil ? 0.4 : 1)
                }
                .id(staged.title)
            } else if let device = state.selected {
                pending(device.pending)
                HStack(spacing: 12) {
                    Button { isChoosingPhotos = true } label: { Label("Photos", systemImage: "photo") }
                    Button { isChoosingFiles = true } label: { Label("Files", systemImage: "folder") }
                }
                .buttonStyle(FilledButton())
            }
        }
    }

    /// A title with some text below it, in the middle of the card.
    private func message(
        _ title: String, _ detail: String, color: Color = Theme.ink, @ViewBuilder more: () -> some View
    ) -> some View {
        VStack(spacing: 8) {
            Text(title).font(.title3.weight(.semibold)).foregroundStyle(color).lineLimit(2)
            if !detail.isEmpty { Text(detail).font(.subheadline) }
            more()
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// Until the other device is reached, or while its owner is being asked.
    @ViewBuilder private func wait(
        for name: String, isAsked: Bool, cancel: @escaping () -> Void
    ) -> some View {
        if isAsked {
            message("Waiting for \(name)", "Choose Yes on that device") {}
        } else {
            message("Connecting", "to \(name)") {}
        }
        Button("Cancel", action: cancel).buttonStyle(FilledButton())
    }

    @ViewBuilder private func progress(_ sending: Snapshot.Sending, _ file: String) -> some View {
        VStack(spacing: 12) {
            Text("\(file) to \(sending.posting ? "your server" : sending.device)")
                .font(.subheadline).lineLimit(1).truncationMode(.middle)
            TransferBar(part: sending.part).frame(height: 16)
            HStack {
                Text(sending.part.formatted(.percent.precision(.fractionLength(0)))).fontWeight(.semibold)
                Spacer()
                Text(sending.pace).foregroundStyle(Theme.muted).lineLimit(1)
            }
            .font(.subheadline).monospacedDigit()
        }
        .frame(maxHeight: .infinity)
        Button("Cancel") { core.run("cancelSending") }.buttonStyle(FilledButton())
    }

    @ViewBuilder private func result(_ outcome: Snapshot.Outcome) -> some View {
        switch outcome.kind {
        case .sent:
            VStack(spacing: 0) {
                // The bar a transfer filled stays, full, until the next one.
                TransferBar(part: 1).frame(height: 16)
                message(outcome.title, outcome.detail, color: Theme.goodText) {}
            }
        case .pending: message(outcome.title, outcome.detail) {}
        // On computers, this tells to drop other files.
        case .cancelled: message(outcome.title, "") {}
        case .failed: message(outcome.title, outcome.detail, color: Theme.bad) {}
        }
    }

    /// Files that wait on the server for the selected device.
    @ViewBuilder private func pending(_ files: [Snapshot.Pending]) -> some View {
        if !files.isEmpty {
            VStack(spacing: 0) {
                Divider().overlay(Theme.line)
                ForEach(files.prefix(3)) { file in
                    HStack(spacing: 0) {
                        Text(file.what).lineLimit(1).truncationMode(.middle)
                        Spacer(minLength: 12)
                        Text("pending…").foregroundStyle(Theme.muted)
                        Button { core.run("takeBack", ["letter": file.letter]) } label: {
                            Image(systemName: "xmark").font(.footnote).foregroundStyle(Theme.muted)
                                .frame(width: 40, height: 40)
                        }
                        .padding(.trailing, -12)
                        .accessibilityLabel("Take back \(file.what)")
                    }
                }
                if files.count > 3 {
                    Text("and \(files.count - 3) more").foregroundStyle(Theme.muted)
                }
            }
            .font(.subheadline)
        }
    }
}
