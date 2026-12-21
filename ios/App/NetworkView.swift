import SwiftUI

/// Who is connected to whom.
struct NetworkView: View {
    let state: Snapshot
    @EnvironmentObject private var core: Core
    @Environment(\.dismiss) private var dismiss

    private typealias Node = Snapshot.Node

    private struct Place {
        let node: Node
        let at: CGPoint
    }

    var body: some View {
        NavigationStack {
            VStack {
                GeometryReader { area in picture(area.size) }
                Text(line).font(.footnote).foregroundStyle(Theme.muted)
                    .multilineTextAlignment(.center)
            }
            .padding()
            .background(Theme.back)
            .navigationTitle("Network")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
        }
    }

    /// More don't fit.
    private var shown: ArraySlice<Node> { state.nodes.prefix(13) }

    private var line: String {
        let hidden = state.nodes.count - shown.count
        return hidden > 0 ? "And \(hidden) more" : state.networkLine
    }

    private func picture(_ size: CGSize) -> some View {
        let radius: CGFloat = shown.count > 8 ? 20 : 28
        let places = places(size, radius)
        return ZStack {
            Canvas { canvas, _ in
                for (from, to, isOnline) in links(places) {
                    var path = Path()
                    path.move(to: from)
                    path.addLine(to: to)
                    let style = StrokeStyle(lineWidth: 2, dash: isOnline ? [] : [4, 5])
                    canvas.stroke(path, with: .color(isOnline ? Theme.good : Theme.muted), style: style)
                }
            }
            .accessibilityHidden(true)
            ForEach(Array(places.enumerated()), id: \.offset) { _, place in
                NodeView(node: place.node, radius: radius) { open(place.node) }
                    .position(place.at)
            }
        }
    }

    /// The first one goes in the middle, the others around it.
    private func places(_ size: CGSize, _ radius: CGFloat) -> [Place] {
        let middle = CGPoint(x: size.width / 2, y: size.height / 2)
        let across = size.width / 2 - 50
        let down = min(size.height / 2 - radius - 44, across * 1.4)
        return shown.enumerated().map { index, node in
            guard index > 0 else { return Place(node: node, at: middle) }
            let angle = (Double(index - 1) / Double(shown.count - 1) - 0.25) * 2 * .pi
            let at = CGPoint(x: middle.x + across * cos(angle), y: middle.y + down * sin(angle))
            return Place(node: node, at: at)
        }
    }

    private func links(_ places: [Place]) -> [(CGPoint, CGPoint, Bool)] {
        guard let center = places.first else { return [] }
        let me = places.first { $0.node.id == state.id }?.at
        let toCenter = places.dropFirst().filter(\.node.linked)
            .map { (center.at, $0.at, $0.node.online && center.node.online) }
        // These don't need anything in between.
        let direct = places.filter { $0.node.nearby && !($0.node.linked && me == center.at) }
            .compactMap { place in me.map { ($0, place.at, true) } }
        return toCenter + direct
    }

    private func open(_ node: Node) {
        guard let id = node.id else { return }
        core.problem = nil
        core.run(node.saved ? "select" : "addFound", ["id": id])
        dismiss()
    }
}

private struct NodeButton: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.opacity(configuration.isPressed ? 0.6 : 1)
    }
}

private struct NodeView: View {
    let node: Snapshot.Node
    let radius: CGFloat
    let open: () -> Void

    var body: some View {
        // Only devices that can be selected or added lead somewhere.
        let leadsSomewhere = node.saved || (node.online && node.kind != .me && node.id != nil)
        Button(action: open) {
            Text(node.name.prefix(1).uppercased())
                .font(.system(size: radius * 0.85, weight: .semibold))
                .foregroundStyle(ink)
                .frame(width: radius * 2, height: radius * 2)
                .background(fill, in: .circle)
                .overlay(Circle().strokeBorder(node.online ? .clear : Theme.muted))
                // Keeps lines from touching. A server has another ring.
                .padding(4)
                .background(Theme.back, in: .circle)
                .overlay {
                    if node.kind == .server {
                        Circle().strokeBorder(node.online ? fill : Theme.muted, lineWidth: 2)
                    }
                }
        }
        .buttonStyle(NodeButton())
        .allowsHitTesting(leadsSomewhere)
        .overlay(alignment: .top) {
            VStack(spacing: 0) {
                Text(node.name).font(.caption).foregroundStyle(Theme.ink)
                Text(node.detail).font(.caption2).foregroundStyle(Theme.muted)
            }
            .lineLimit(1)
            .padding(.horizontal, 4)
            // Lines shouldn't run through this either.
            .background(Theme.back)
            .frame(width: 108)
            .fixedSize()
            .offset(y: radius * 2 + 10)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(node.name)
        .accessibilityValue(node.detail)
        .accessibilityAddTraits(leadsSomewhere ? .isButton : [])
        .accessibilityAction(.default, open)
    }

    private var fill: Color {
        switch (node.kind, node.online) {
        case (.me, _): Theme.ink
        case (_, true): Theme.good
        case (_, false): Theme.back
        }
    }

    private var ink: Color {
        switch (node.kind, node.online) {
        case (.me, _): Theme.back
        case (_, true): Theme.surface
        case (_, false): Theme.muted
        }
    }
}
