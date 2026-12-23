import AWSBedrockRuntime
import Foundation
import Testing
@testable import BedrockTurn

/// Opt in with the approved AWS profile. The search result is synthetic.
@Test(.enabled(if: ProcessInfo.processInfo.environment["TA_BEDROCK_LIVE_TEST"] == "1"))
func bedrockContinuesAfterSearch() async throws {
    let probeCode = UUID().uuidString
    let client = try BedrockRuntimeClient(region: "us-east-1")
    let turn = BedrockConversation(client: client)
    var calls = 0
    var text = ""
    let history = try await turn.respond(
        modelID: "us.anthropic.claude-sonnet-4-6",
        system: [.text("Use okg_search to look up the probe code. Return the exact code.")],
        messages: [.init(content: [.text("What is the probe code?")], role: .user)],
        search: { _, _, _ in
            calls += 1
            return probeCode
        },
        onText: { text += $0 }
    )
    #expect(calls == 1)
    #expect(history.count == 3)
    #expect(text.contains(probeCode))
}
