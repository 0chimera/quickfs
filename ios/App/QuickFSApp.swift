import SwiftUI

@main
struct QuickFSApp: App {
    @StateObject private var core = Core()

    var body: some Scene {
        WindowGroup {
            Group {
                if let state = core.state {
                    DevicesView(state: state)
                } else {
                    Text("QuickFS can't start: \(core.failure ?? "")").padding()
                }
            }
            .environmentObject(core)
            .tint(Theme.ink)
            .onOpenURL { core.stage($0) }
        }
    }
}
