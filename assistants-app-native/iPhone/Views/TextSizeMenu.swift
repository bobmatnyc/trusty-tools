import SwiftUI

enum TextSizing {
    static let sizes = DynamicTypeSize.allCases.sorted()

    static func index(_ size: DynamicTypeSize) -> Int {
        sizes.firstIndex(of: size) ?? sizes.firstIndex(of: .large)!
    }

    static func adjusted(_ base: DynamicTypeSize, by offset: Int) -> DynamicTypeSize {
        let baseIndex = index(base)
        let step = min(max(offset, -baseIndex), sizes.count - 1 - baseIndex)
        return sizes[baseIndex + step]
    }
}

/// The app's own text size, on top of the system's (#14212: a row under the gear).
struct TextSizeRow: View {
    let systemSize: DynamicTypeSize
    @Binding var offset: Int

    var body: some View {
        let base = TextSizing.index(systemSize)
        let current = TextSizing.index(TextSizing.adjusted(systemSize, by: offset))
        let shown = offset == 0 ? "Default" : (current - base).formatted(.number.sign(strategy: .always()))
        VStack(alignment: .leading, spacing: 8) {
            Stepper {
                LabeledContent("Text size", value: shown)
            } onIncrement: {
                if current < TextSizing.sizes.count - 1 { offset = current - base + 1 }
            } onDecrement: {
                if current > 0 { offset = current - base - 1 }
            }
            .accessibilityValue(shown)
            if offset != 0 { Button("Use system text size") { offset = 0 }.buttonStyle(.borderless) }
        }
    }
}
