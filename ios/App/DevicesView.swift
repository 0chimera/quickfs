import SwiftUI

/// The main page: pick a device, send files to it.
struct DevicesView: View {
    enum Page: String, Identifiable {
        case received, network, settings

        var id: String { rawValue }
    }

    let state: Snapshot
    @EnvironmentObject private var core: Core
    @State private var page: Page?
    @State private var isCopied = false
    @State private var isAdding = false
    @State private var typed = ""

    var body: some View {
        VStack(spacing: 0) {
            header
            // The card gets what the list doesn't need.
            ViewThatFits(in: .vertical) {
                list
                ScrollView { list }
            }
            .layoutPriority(1)
            Card(state: state)
                .frame(minHeight: 230, maxHeight: .infinity)
                .padding(.top, 10)
            footer
        }
        .padding(.horizontal, 16)
        .background(Theme.back.ignoresSafeArea())
        .foregroundStyle(Theme.ink)
        .sheet(item: $page) { page in
            switch page {
            case .received: ReceivedView()
            case .network: NetworkView(state: state)
            case .settings: SettingsView(state: state)
            }
        }
        .alert("Add by ID", isPresented: $isAdding) {
            TextField("XXXX-XXXX-XXXX", text: $typed)
                .textInputAutocapitalization(.characters)
                .autocorrectionDisabled()
            Button("Cancel", role: .cancel) {}
            Button("Add") {
                core.problem = core.run("add", ["id": typed])
                if core.problem == nil { typed = "" }
            }
        } message: {
            Text("Enter the ID that QuickFS shows on the other device.")
        }
        .onChange(of: state.question) { question in
            // Someone is waiting for an answer.
            if question != nil { page = nil }
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                Text(state.name).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(1)
                Spacer()
                icon("tray.and.arrow.down", "Received files", .received)
                icon("point.3.connected.trianglepath.dotted", "Network", .network)
                icon("gearshape", "Settings", .settings)
            }
            .padding(.trailing, -10)
            Button {
                UIPasteboard.general.string = state.id
                isCopied = true
                Task {
                    try? await Task.sleep(for: .seconds(1.5))
                    isCopied = false
                }
            } label: {
                HStack(alignment: .firstTextBaseline) {
                    Text(state.id)
                        .font(.system(.title2, design: .monospaced))
                        .lineLimit(1).minimumScaleFactor(0.6)
                    Spacer()
                    Text(isCopied ? "Copied" : "Copy").font(.subheadline).foregroundStyle(Theme.muted)
                }
                .frame(minHeight: 44)
                .contentShape(.rect)
            }
            .accessibilityLabel("This iPhone's ID, \(state.id)")
            .accessibilityHint("Copies it")
        }
        .padding(.bottom, 6)
    }

    private func icon(_ image: String, _ label: String, _ page: Page) -> some View {
        Button { self.page = page } label: {
            Image(systemName: image).font(.body).foregroundStyle(Theme.muted)
                .frame(width: 44, height: 44)
        }
        .accessibilityLabel(label)
    }

    private var list: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(Array(state.devices.enumerated()), id: \.element.id) { index, device in
                if !device.isSaved && (index == 0 || state.devices[index - 1].section != device.section) {
                    Text(device.section).font(.footnote).foregroundStyle(Theme.muted)
                        .padding(.top, 10)
                        .accessibilityAddTraits(.isHeader)
                }
                DeviceRow(device: device, isSelected: device.id == state.selected?.id)
            }
            Button { isAdding = true } label: {
                Label("Add by ID", systemImage: "plus")
                    .padding(.horizontal, 10)
                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                    .contentShape(.rect)
            }
        }
    }

    /// What is arriving, or what happened last.
    @ViewBuilder private var footer: some View {
        Group {
            if let receiving = state.receiving {
                VStack(spacing: 8) {
                    HStack {
                        Text(receiving.line).lineLimit(1)
                        Spacer()
                        Text(receiving.part.formatted(.percent.precision(.fractionLength(0))))
                            .fontWeight(.semibold).monospacedDigit()
                    }
                    TransferBar(part: receiving.part).frame(height: 8)
                }
            } else if let notice = state.notice {
                HStack {
                    Text(notice.text).lineLimit(2)
                        .foregroundStyle(notice.failed ? Theme.bad : Theme.muted)
                    Spacer()
                    if notice.path != nil {
                        Button("Show") {
                            page = .received
                            core.run("dismiss")
                        }
                        .fontWeight(.semibold)
                    } else if notice.undo {
                        Button("Undo") { core.run("undo") }.fontWeight(.semibold)
                    }
                }
            }
        }
        .font(.subheadline)
        .frame(maxWidth: .infinity, minHeight: 56, alignment: .leading)
    }
}

private struct DeviceRow: View {
    let device: Snapshot.Device
    let isSelected: Bool
    @EnvironmentObject private var core: Core

    var body: some View {
        HStack(spacing: 0) {
            Button(action: choose) {
                HStack(spacing: 12) {
                    // Filled when online, a ring when not.
                    Circle()
                        .strokeBorder(device.online ? Theme.good : Theme.muted, lineWidth: device.online ? 5 : 2)
                        .frame(width: 10, height: 10)
                    Text(device.name).lineLimit(1)
                    Spacer(minLength: 0)
                    if device.isSaved {
                        Text(device.detail).font(.footnote)
                            .foregroundStyle(isSelected ? Theme.line : Theme.muted)
                    } else {
                        Text("Add").font(.subheadline.weight(.semibold))
                    }
                }
                .padding(.horizontal, 12)
                .frame(minHeight: 44)
                .contentShape(.rect)
            }
            .accessibilityLabel(device.name)
            .accessibilityValue(device.online ? "online" : "offline")
            .accessibilityHint(device.isSaved ? device.detail : "Adds this device")
            .accessibilityAddTraits(isSelected ? .isSelected : [])
            if isSelected {
                Button { core.run("remove", ["id": device.id]) } label: {
                    Image(systemName: "xmark").font(.footnote).frame(width: 40, height: 44)
                }
                .accessibilityLabel("Remove \(device.name)")
            }
        }
        .foregroundStyle(isSelected ? Theme.back : Theme.ink)
        .background(isSelected ? Theme.ink : .clear, in: .rect(cornerRadius: 10))
    }

    private func choose() {
        core.problem = nil
        core.run(device.isSaved ? "select" : "addFound", ["id": device.id])
    }
}
