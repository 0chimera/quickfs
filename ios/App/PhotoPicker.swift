import PhotosUI
import SwiftUI

/// The system's way to choose photos and videos. The app only gets to see those.
struct PhotoPicker: UIViewControllerRepresentable {
    let done: ([PHPickerResult]) -> Void

    func makeUIViewController(context: Context) -> PHPickerViewController {
        var configuration = PHPickerConfiguration()
        configuration.selectionLimit = 0
        configuration.selection = .ordered
        // Nothing should be converted.
        configuration.preferredAssetRepresentationMode = .current
        let picker = PHPickerViewController(configuration: configuration)
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ picker: PHPickerViewController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(done: done) }

    final class Coordinator: PHPickerViewControllerDelegate {
        let done: ([PHPickerResult]) -> Void

        init(done: @escaping ([PHPickerResult]) -> Void) { self.done = done }

        func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
            done(results)
        }
    }

    /// Gets the files behind the chosen photos, which may be in iCloud.
    static func fetch(_ results: [PHPickerResult]) async throws -> Parcel {
        var parcel = Parcel()
        do {
            for result in results {
                try Task.checkCancellation()
                parcel = parcel.adding(copy: try await fetch(result.itemProvider))
            }
        } catch {
            parcel.discard()
            throw error
        }
        return parcel
    }

    private static func fetch(_ item: NSItemProvider) async throws -> URL {
        let types = item.registeredTypeIdentifiers.compactMap { UTType($0) }
        // Others hold a photo together with its video, which only Photos understands.
        let type = types.first { $0.conforms(to: .image) || $0.conforms(to: .movie) } ?? .item
        // The name it has in Photos.
        let title = item.suggestedName
        return try await withCheckedThrowingContinuation { done in
            item.loadFileRepresentation(forTypeIdentifier: type.identifier) { file, error in
                let kept = Result<URL, Error> {
                    guard let file else { throw error ?? CocoaError(.fileReadUnknown) }
                    let name = title ?? file.deletingPathExtension().lastPathComponent
                    let suffix = "." + file.pathExtension
                    let isComplete = name.lowercased().hasSuffix(suffix.lowercased())
                    return try Parcel.keep(file, as: isComplete ? name : name + suffix)
                }
                done.resume(with: kept)
            }
        }
    }
}
