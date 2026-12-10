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

struct TextSizeMenu: View {
    let systemSize: DynamicTypeSize
    @Binding var offset: Int

    var body: some View {
        let base = TextSizing.index(systemSize)
        let current = TextSizing.index(TextSizing.adjusted(systemSize, by: offset))
        Menu {
            Button("Larger", systemImage: "plus.magnifyingglass") { offset = current - base + 1 }
                .disabled(current == TextSizing.sizes.count - 1)
            Button("Smaller", systemImage: "minus.magnifyingglass") { offset = current - base - 1 }
                .disabled(current == 0)
            Divider()
            Button("Use system text size", systemImage: "arrow.counterclockwise") { offset = 0 }
                .disabled(offset == 0)
        } label: {
            Image(systemName: "textformat.size").frame(width: 44, height: 44)
        }
        .accessibilityLabel("Text size")
    }
}
