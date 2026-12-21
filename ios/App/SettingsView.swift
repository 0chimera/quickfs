import SwiftUI

struct SettingsView: View {
    let state: Snapshot
    @EnvironmentObject private var core: Core
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var server = ""
    /// Why something couldn't be saved.
    @State private var problem: String?
    @FocusState private var focus: Field?

    private enum Field { case name, server }

    var body: some View {
        NavigationStack {
            Form {
                Section("Name") {
                    TextField("Name", text: $name)
                        .focused($focus, equals: .name)
                        .onSubmit(save)
                }
                Section {
                    Toggle("Reach devices anywhere", isOn: Binding(
                        get: { state.internet },
                        set: { core.run("internet", ["on": $0]) }))
                    .tint(Theme.good)
                } footer: {
                    Text(state.server.isEmpty
                        ? "Uses the internet. Off keeps to this network."
                        : "Through your server. Off keeps to this network.")
                }
                Section {
                    TextField("None", text: $server)
                        .focused($focus, equals: .server)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .onSubmit(save)
                    LabeledContent("Status") {
                        Text(state.serverLine).foregroundStyle(statusColor)
                    }
                } header: {
                    Text("Own server")
                } footer: {
                    Text("Enter its address, like 203.0.113.7. It connects your devices, and keeps files for those that are offline.")
                }
                Section {
                    if state.allowed.isEmpty {
                        Text("Nobody yet. New devices ask you first.").foregroundStyle(Theme.muted)
                    }
                    ForEach(state.allowed) { device in
                        LabeledContent(device.name) {
                            Button("Remove") { core.run("revoke", ["id": device.id]) }
                                .accessibilityLabel("Remove \(device.name)")
                        }
                    }
                } header: {
                    Text("Can send files here")
                } footer: {
                    Text("iOS only lets this iPhone receive files while QuickFS is open. With your own server, files wait there until then.")
                }
            }
            .scrollContentBackground(.hidden)
            .background(Theme.back)
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        save()
                        if problem == nil { dismiss() }
                    }
                }
            }
            .alert(
                "That didn't work", isPresented: .constant(problem != nil), presenting: problem
            ) { _ in
                Button("OK") { problem = nil }
            } message: { Text($0) }
        }
        .onAppear {
            name = state.name
            server = state.server
        }
        .onChange(of: focus) { _ in save() }
    }

    private var statusColor: Color {
        switch state.serverState {
        case .connected: Theme.goodText
        case .failed: Theme.bad
        case .none, .waiting: Theme.muted
        }
    }

    private func save() {
        if name != state.name {
            problem = core.run("rename", ["name": name])
            if problem == nil { name = core.state?.name ?? name }
        }
        if server != state.server, problem == nil {
            problem = core.run("server", ["address": server])
            if problem == nil { server = core.state?.server ?? server }
        }
    }
}
