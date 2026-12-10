import AWSBedrockRuntime
import Smithy
import SmithyJSON

public struct BedrockConversation {
    public typealias Model = BedrockRuntimeClientTypes
    public typealias Search = (_ toolID: String, _ query: String, _ limit: Int?) async throws -> String

    private let request: (ConverseStreamInput) async throws -> ConverseStreamOutput

    /// Supply a regional client with a short-lived credential for the paired device.
    public init(client: BedrockRuntimeClient) {
        request = { try await client.converseStream(input: $0) }
    }

    init(request: @escaping (ConverseStreamInput) async throws -> ConverseStreamOutput) {
        self.request = request
    }

    public func respond(modelID: String, system: [Model.SystemContentBlock], messages: [Model.Message],
                        search: Search, onText: (String) -> Void) async throws -> [Model.Message] {
        let schema = try Document.make(from: [
            "type": "object",
            "properties": ["query": ["type": "string"], "max_results": ["type": "integer"]],
            "required": ["query"]
        ] as [String: Any])
        let tool = Model.Tool.toolspec(.init(description: "Search the user's knowledge graph.",
                                             inputSchema: .json(schema), name: "okg_search"))
        var history = messages
        var seen = Set<String>()
        for round in 0...4 {
            try Task.checkCancellation()
            let input = ConverseStreamInput(messages: history, modelId: modelID, system: system,
                                            toolConfig: .init(tools: [tool]))
            let output = try await request(input)
            guard let stream = output.stream else { throw TurnFailure.invalidStream }
            var reply = StreamedReply()
            var started = false
            var reason: Model.StopReason?
            for try await event in stream {
                try Task.checkCancellation()
                switch event {
                case .messagestart(let start) where !started && start.role == .assistant:
                    started = true
                case .contentblockstart(let block) where started && reason == nil:
                    guard case .tooluse(let tool) = block.start else { throw TurnFailure.invalidStream }
                    try reply.startTool(index: block.contentBlockIndex, name: tool.name, id: tool.toolUseId)
                case .contentblockdelta(let block) where started && reason == nil:
                    switch block.delta {
                    case .text(let fragment):
                        try reply.text(index: block.contentBlockIndex, fragment: fragment)
                        onText(fragment)
                    case .tooluse(let update):
                        try reply.arguments(index: block.contentBlockIndex, fragment: update.input)
                    default: throw TurnFailure.invalidStream
                    }
                case .contentblockstop(let block) where started && reason == nil:
                    try reply.close(index: block.contentBlockIndex)
                case .messagestop(let stop) where started && reason == nil:
                    guard stop.stopReason == .endTurn || stop.stopReason == .toolUse
                    else { throw TurnFailure.invalidStream }
                    reason = stop.stopReason
                case .metadata where reason != nil: break
                default: throw TurnFailure.invalidStream
                }
            }
            guard let reason else { throw TurnFailure.invalidStream }
            let blocks = try reply.finish(toolRequested: reason == .toolUse)
            guard reason != .toolUse || round < 4 else { throw TurnFailure.exceededToolRounds }
            var content: [Model.ContentBlock] = []
            for block in blocks {
                switch block {
                case .text(let text): content.append(.text(text))
                case .search(let id, let args):
                    guard seen.insert(id).inserted else { throw TurnFailure.invalidStream }
                    var values: [String: Any] = ["query": args.query]
                    if let limit = args.max_results { values["max_results"] = limit }
                    content.append(.tooluse(.init(input: try Document.make(from: values),
                                                  name: "okg_search", toolUseId: id)))
                }
            }
            history.append(.init(content: content, role: .assistant))
            if reason == .endTurn { return Array(history.dropFirst(messages.count)) }
            var results: [Model.ContentBlock] = []
            for case .search(let id, let args) in blocks {
                try Task.checkCancellation()
                let result = try await search(id, args.query, args.max_results)
                results.append(.toolresult(.init(content: [.text(result)], status: .success, toolUseId: id)))
            }
            history.append(.init(content: results, role: .user))
        }
        throw TurnFailure.exceededToolRounds
    }
}
