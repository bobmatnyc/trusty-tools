import Testing
@testable import BedrockTurn

@Test func streamedToolInputPreservesOrderAndCallID() throws {
    var reply = StreamedReply()
    try reply.text(index: 0, fragment: "Looking ")
    try reply.text(index: 0, fragment: "that up.")
    try reply.close(index: 0)
    try reply.startTool(index: 1, name: "okg_search", id: "call_1")
    try reply.arguments(index: 1, fragment: #"{"query":"meet"#)
    try reply.arguments(index: 1, fragment: #"ing","max_results":3}"#)
    #expect(throws: TurnFailure.self) { try reply.finish(toolRequested: true) }
    try reply.close(index: 1)
    let blocks = try reply.finish(toolRequested: true)
    #expect(blocks == [.text("Looking that up."), .search(id: "call_1", arguments: .init(query: "meeting", max_results: 3))])
    #expect(throws: TurnFailure.self) { try reply.finish(toolRequested: false) }
}

@Test func unadvertisedToolsAndBadIndicesAreRejected() {
    var reply = StreamedReply()
    #expect(throws: TurnFailure.self) { try reply.startTool(index: 0, name: "calendar_write", id: "x") }
    #expect(throws: TurnFailure.self) { try reply.text(index: 2, fragment: "hello") }
}

@Test func textOnlyReplyRequiresClosedBlock() throws {
    var reply = StreamedReply()
    try reply.text(index: 0, fragment: "Hello")
    #expect(throws: TurnFailure.self) { try reply.finish(toolRequested: false) }
    try reply.close(index: 0)
    #expect(try reply.finish(toolRequested: false) == [.text("Hello")])
}
