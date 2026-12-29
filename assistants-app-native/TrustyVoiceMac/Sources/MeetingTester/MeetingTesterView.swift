import SwiftUI

public struct MeetingTesterView: View {
    let model: MeetingTesterModel

    public init(model: MeetingTesterModel) { self.model = model }

    public var body: some View {
        Text("Not ready yet.").foregroundStyle(.secondary)
    }
}
