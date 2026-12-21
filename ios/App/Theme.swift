import SwiftUI

/// The same look as on the other systems.
enum Theme {
    static let back = color(0xF3F4F6, 0x16181C)
    static let surface = color(0xFFFFFF, 0x1F2227)
    static let ink = color(0x16181D, 0xECEEF1)
    static let muted = color(0x656B76, 0x9AA1AC)
    static let line = color(0xD8DBE1, 0x363B44)
    static let good = color(0x1E9E5A, 0x3DBB78)
    static let goodText = color(0x147A44, 0x5CD394)
    static let bad = color(0xBE2F1C, 0xFF7A66)

    private static func color(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(UIColor { traits in
            let value = traits.userInterfaceStyle == .dark ? dark : light
            let part = { (shift: UInt32) in CGFloat(value >> shift & 0xFF) / 255 }
            return UIColor(red: part(16), green: part(8), blue: part(0), alpha: 1)
        })
    }
}

struct FilledButton: ButtonStyle {
    var isStrong = false

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .lineLimit(1)
            .frame(maxWidth: .infinity, minHeight: 50)
            .foregroundStyle(isStrong ? Theme.back : Theme.ink)
            .background(isStrong ? Theme.ink : Theme.line, in: .rect(cornerRadius: 12))
            .opacity(configuration.isPressed ? 0.6 : 1)
    }
}

/// Green, and as full as the transfer is done.
struct TransferBar: View {
    let part: Double

    var body: some View {
        GeometryReader { area in
            ZStack(alignment: .leading) {
                Capsule().fill(Theme.line)
                Capsule().fill(Theme.good)
                    .frame(width: max(area.size.height, area.size.width * min(part, 1)))
                    .opacity(part > 0 ? 1 : 0)
            }
        }
        .animation(.linear(duration: 0.1), value: part)
        .accessibilityElement()
        .accessibilityLabel("Progress")
        .accessibilityValue(part.formatted(.percent.precision(.fractionLength(0))))
    }
}
