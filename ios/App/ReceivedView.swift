import QuickLook
import SwiftUI
import UniformTypeIdentifiers

/// The files that arrived, newest first. They are also in the Files app.
struct ReceivedView: View {
    private struct Item: Identifiable {
        let url: URL
        let isFolder: Bool
        let detail: String
        let date: Date

        var id: URL { url }
    }

    @EnvironmentObject private var core: Core
    @Environment(\.dismiss) private var dismiss
    @State private var items: [Item] = []
    @State private var preview: URL?
    @State private var problem: String?

    var body: some View {
        NavigationStack {
            List {
                ForEach(items) { item in
                    Button { open(item) } label: { row(item) }
                        .listRowBackground(Theme.surface)
                        .contextMenu {
                            ShareLink(item: item.url)
                            Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
                        }
                        .swipeActions {
                            Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
                        }
                }
            }
            .scrollContentBackground(.hidden)
            .background(Theme.back)
            .overlay {
                if items.isEmpty {
                    Text("Files that others send you show up here.")
                        .foregroundStyle(Theme.muted).multilineTextAlignment(.center).padding()
                }
            }
            .navigationTitle("Received")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Open in Files") { showInFiles(Core.received) }
                }
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
            .quickLookPreview($preview, in: items.filter { !$0.isFolder }.map(\.url))
            .alert(
                "That didn't work", isPresented: .constant(problem != nil), presenting: problem
            ) { _ in
                Button("OK") { problem = nil }
            } message: { Text($0) }
        }
        .onAppear(perform: load)
        .onChange(of: core.state?.notice) { _ in load() }
    }

    private func row(_ item: Item) -> some View {
        HStack(spacing: 14) {
            Image(systemName: symbol(item)).font(.title3).foregroundStyle(Theme.muted).frame(width: 28)
            VStack(alignment: .leading, spacing: 2) {
                Text(item.url.lastPathComponent).lineLimit(1).truncationMode(.middle)
                Text(item.detail).font(.footnote).foregroundStyle(Theme.muted)
            }
        }
        .foregroundStyle(Theme.ink)
        .frame(minHeight: 40)
    }

    private func symbol(_ item: Item) -> String {
        if item.isFolder { return "folder" }
        let type = UTType(filenameExtension: item.url.pathExtension) ?? .data
        let symbols: [(UTType, String)] = [
            (.image, "photo"), (.movie, "film"), (.audio, "waveform"), (.archive, "doc.zipper"),
        ]
        return symbols.first { type.conforms(to: $0.0) }?.1 ?? "doc"
    }

    private func load() {
        let keys: Set<URLResourceKey> = [
            .isDirectoryKey, .fileSizeKey, .addedToDirectoryDateKey, .creationDateKey,
        ]
        let files = try? FileManager.default.contentsOfDirectory(
            at: Core.received, includingPropertiesForKeys: Array(keys), options: .skipsHiddenFiles)
        items = (files ?? []).filter { $0.lastPathComponent != "Inbox" }.compactMap { url in
            guard let values = try? url.resourceValues(forKeys: keys) else { return nil }
            let isFolder = values.isDirectory ?? false
            let date = values.addedToDirectoryDate ?? values.creationDate ?? .distantPast
            let size = isFolder ? "Folder" : Int64(values.fileSize ?? 0).formatted(.byteCount(style: .memory))
            let when = date.formatted(.relative(presentation: .named))
            return Item(url: url, isFolder: isFolder, detail: "\(size), \(when)", date: date)
        }
        .sorted { $0.date > $1.date }
    }

    private func open(_ item: Item) {
        if item.isFolder { showInFiles(item.url) } else { preview = item.url }
    }

    private func showInFiles(_ url: URL) {
        var link = URLComponents(url: url, resolvingAgainstBaseURL: false)
        link?.scheme = "shareddocuments"
        if let link = link?.url { UIApplication.shared.open(link) }
    }

    private func delete(_ item: Item) {
        do {
            try FileManager.default.removeItem(at: item.url)
        } catch {
            problem = error.localizedDescription
        }
        load()
    }
}
