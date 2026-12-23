import Foundation

enum TurnFailure: Error {
    case invalidStream, unsupportedTool, invalidArguments, exceededToolRounds
}

struct SearchArguments: Decodable, Equatable {
    let query: String
    let max_results: Int?
}

enum ReplyBlock: Equatable {
    case text(String)
    case search(id: String, arguments: SearchArguments)
}

/// Assemble complete Bedrock content blocks before executing any tool.
struct StreamedReply {
    private enum Partial {
        case text(String)
        case tool(String, String)
    }
    private var partial: Partial?
    private(set) var blocks: [ReplyBlock] = []
    private var ids: Set<String> = []

    mutating func startTool(index: Int?, name: String?, id: String?) throws {
        guard name == "okg_search" else { throw TurnFailure.unsupportedTool }
        guard partial == nil, index == blocks.count, let id, !id.isEmpty, ids.insert(id).inserted
        else { throw TurnFailure.invalidStream }
        partial = .tool(id, "")
    }

    mutating func text(index: Int?, fragment: String) throws {
        guard index == blocks.count else { throw TurnFailure.invalidStream }
        switch partial {
        case nil: partial = .text(fragment)
        case .text(let existing): partial = .text(existing + fragment)
        case .tool: throw TurnFailure.invalidStream
        }
    }

    mutating func arguments(index: Int?, fragment: String?) throws {
        guard index == blocks.count, let fragment, case .tool(let id, let existing) = partial
        else { throw TurnFailure.invalidStream }
        partial = .tool(id, existing + fragment)
    }

    mutating func close(index: Int?) throws {
        guard index == blocks.count, let partial else { throw TurnFailure.invalidStream }
        switch partial {
        case .text(let text): blocks.append(.text(text))
        case .tool(let id, let json):
            let arguments = try JSONDecoder().decode(SearchArguments.self, from: Data(json.utf8))
            guard !arguments.query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  (1...50).contains(arguments.max_results ?? 1)
            else { throw TurnFailure.invalidArguments }
            blocks.append(.search(id: id, arguments: arguments))
        }
        self.partial = nil
    }

    func finish(toolRequested: Bool) throws -> [ReplyBlock] {
        guard partial == nil, !blocks.isEmpty, toolRequested == !ids.isEmpty
        else { throw TurnFailure.invalidStream }
        return blocks
    }
}
