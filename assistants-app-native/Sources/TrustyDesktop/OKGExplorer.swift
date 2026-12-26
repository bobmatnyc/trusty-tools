import SwiftUI

/// The place of the OKG Explorer (#14391) until its lists can be read.
///
/// What: says what is not there yet. It asks for nothing and shows no entry or count.
/// Test: `PhoneSettingsTests`.
struct OKGExplorer: View {
    let assistant: String

    static func summary(_ assistant: String) -> String {
        "The OKG Explorer will show the knowledge graph of \(assistant). This version of the app cannot read it yet."
    }

    static let parts = [
        (name: "Browse", text: "Entries by type", symbol: "list.bullet"),
        (name: "Search", text: "Entries by name or word", symbol: "magnifyingglass"),
        (name: "Graph", text: "How entries are related", symbol: "point.3.connected.trianglepath.dotted"),
    ]

    var body: some View {
        Form {
            Section {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Not available yet").font(.headline).accessibilityAddTraits(.isHeader)
                    Text(Self.summary(assistant))
                }.padding(.vertical, 4)
            }
            Section("Not there yet") {
                ForEach(Self.parts, id: \.name) { part in
                    Label {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(part.name)
                            Text(part.text).font(.callout)
                        }
                    } icon: { Image(systemName: part.symbol) }
                        .foregroundStyle(Foundry.secondary).accessibilityElement(children: .combine)
                }
            }
        }
        .navigationTitle("OKG Explorer")
    }
}
