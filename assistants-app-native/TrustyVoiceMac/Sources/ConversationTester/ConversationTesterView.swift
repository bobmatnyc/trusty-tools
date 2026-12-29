import SwiftUI

public struct ConversationTesterView: View {
    let model: ConversationTesterModel

    public init(model: ConversationTesterModel) { self.model = model }

    public var body: some View {
        Text("Not ready yet.").foregroundStyle(.secondary)
    }
}
