import AWSBedrockRuntime
import Testing
@testable import BedrockTurn

private typealias Model = BedrockRuntimeClientTypes

private func stream(_ events: [Model.ConverseStreamOutput]) -> ConverseStreamOutput {
    .init(stream: AsyncThrowingStream { continuation in
        for event in events { continuation.yield(event) }
        continuation.finish()
    })
}

@Test func readOnlyToolRoundTrip() async throws {
    var calls = 0
    let conversation = BedrockConversation { request in
        #expect(request.modelId == "us.anthropic.claude-sonnet-4-6")
        calls += 1
        if calls == 1 {
            return stream([
                .messagestart(.init(role: .assistant)),
                .contentblockstart(.init(contentBlockIndex: 0, start: .tooluse(.init(name: "okg_search", toolUseId: "a")))),
                .contentblockdelta(.init(contentBlockIndex: 0, delta: .tooluse(.init(input: #"{"query":"trains"}"#)))),
                .contentblockstop(.init(contentBlockIndex: 0)),
                .messagestop(.init(stopReason: .toolUse))
            ])
        }
        let messages = try #require(request.messages)
        #expect(messages.count == 3)
        guard case .toolresult(let result) = messages.last?.content?.first,
              case .text("found entry") = result.content?.first
        else { throw TurnFailure.invalidStream }
        #expect(result.toolUseId == "a")
        return stream([
            .messagestart(.init(role: .assistant)),
            .contentblockdelta(.init(contentBlockIndex: 0, delta: .text("Here it is."))),
            .contentblockstop(.init(contentBlockIndex: 0)),
            .messagestop(.init(stopReason: .endTurn))
        ])
    }
    var displayed = ""
    let added = try await conversation.respond(modelID: "us.anthropic.claude-sonnet-4-6", system: [],
        messages: [.init(content: [.text("Find trains")], role: .user)], search: { id, query, _ in
            #expect(id == "a" && query == "trains")
            return "found entry"
        }, onText: { displayed += $0 })
    #expect(added.count == 3 && calls == 2 && displayed == "Here it is.")
}

@Test func disconnectedToolRequestNeverRunsOnMac() async {
    let conversation = BedrockConversation { _ in
        stream([
            .messagestart(.init(role: .assistant)),
            .contentblockstart(.init(contentBlockIndex: 0, start: .tooluse(.init(name: "okg_search", toolUseId: "a")))),
            .contentblockdelta(.init(contentBlockIndex: 0, delta: .tooluse(.init(input: #"{"query":"trains"}"#)))),
            .contentblockstop(.init(contentBlockIndex: 0))
        ])
    }
    do {
        _ = try await conversation.respond(modelID: "example", system: [], messages: [],
            search: { _, _, _ in
                Issue.record("A disconnected request dispatched a tool")
                return ""
            }, onText: { _ in })
        Issue.record("A truncated stream completed")
    } catch TurnFailure.invalidStream {
        // Expected after connection loss before the message-stop event.
    } catch {
        Issue.record("Unexpected error: \(error)")
    }
}
