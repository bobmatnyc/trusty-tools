import Foundation

/// The turn that carried an answer, once the server has taken it.
@MainActor private final class PostedTurn { var id: String? }

/// Why: an answer must reach the assistant as it does from the web page (#14331): the server checks it, writes
/// the owner turn and marks the request in one step, and the app then streams that turn as any other.
/// What: both functions return the text to show in the question, or nil when there is nothing to say.
/// `ChatStore.settling` and the stored state let one tap through; the server refuses a second answer (409).
/// An answer is never a write approval: its text starts with "Answer to request", and the gate takes only a "yes".
/// Test: `OwnerRequestStoreTests`.
extension ChatStore {
    static let answerLost = "The answer may not have reached the assistant. You can send it again."
    static let decidedElsewhere = "This question was already answered or dismissed, perhaps on another device. This tap changed nothing."
    static let answerCut = "The reply to your answer did not finish. The question is open again."
    static let answerUnread = "Answered, but the assistant has not replied. If no reply comes, send the answer as a message."

    /// The server holds the answer, but its turn has no reply, as after a lock before the turn's stream opened.
    func awaitsReply(_ request: OwnerRequest, in key: ThreadKey) -> Bool {
        guard request.status == .answered, let turn = request.answerTurn else { return false }
        return messages[key]?.contains { $0.id == turn + ".status" } ?? false
    }

    /// The server's 409 for a question that is no longer open ("request is answered, not open").
    private static func wasDecided(_ reason: String) -> Bool { reason.hasSuffix(", not open") }

    /// Neither the receipt nor the stored state could be read.
    private static func unconfirmed(_ reason: String) -> String {
        "Not confirmed: " + reason + " Reload the conversation to see where it stands."
    }

    func request(_ turn: String, in key: ThreadKey) -> OwnerRequest? {
        messages[key]?.first { $0.replyTurnID == turn }?.request
    }

    func answerRequest(_ turn: String, in key: ThreadKey, with answers: [String: OwnerRequest.Value]) async -> String? {
        guard let request = self.request(turn, in: key), request.status == .open, !settling.contains(turn) else { return nil }
        let values = request.complete(answers)
        if let gap = request.gap(in: values) { return gap.label + " is required" }
        guard !busy.contains(key), !editingThreads.contains(key) else {
            return "Not sent: the assistant is busy. Send the answer when its reply ends."
        }
        settling.insert(turn)
        defer { settling.remove(turn) }
        let taken = PostedTurn()
        await send(key, voiceText: request.answerText(values), posting: { [self] in
            let receipt = try await api.answer(key, turn: turn, request: request.id, values: values)
            taken.id = receipt.turn_id
            setRequest(receipt.request?.value ?? request.settled(.answered, values: values), of: turn, in: key)
            return receipt
        })
        guard let posted = taken.id else {
            let reason = errors[key] ?? "TA refused the request."
            errors[key] = nil
            let known = await syncRequests(key)
            if Self.wasDecided(reason) { return Self.decidedElsewhere }
            // The server may have taken the answer, and only its receipt got lost.
            guard self.request(turn, in: key)?.status == .open else { return nil }
            return known ? "Not sent: " + reason : Self.unconfirmed(reason)
        }
        guard latestCompletedTurn[key] != posted else { return nil }
        // The assistant reads an answer only when its turn streams, so a turn that never opened is
        // taken back, which opens the question again. An opened stream is left alone.
        let opened = openedStream[key] == posted
        if !opened { _ = try? await api.stop(posted, in: key) }
        await syncRequests(key)
        return self.request(turn, in: key)?.status == .open ? (opened ? Self.answerCut : Self.answerLost) : nil
    }

    func dismissRequest(_ turn: String, in key: ThreadKey) async -> String? {
        guard let request = self.request(turn, in: key), request.status == .open, settling.insert(turn).inserted else { return nil }
        defer { settling.remove(turn) }
        do {
            let saved = try await api.dismiss(key, turn: turn, request: request.id)
            setRequest(saved ?? request.settled(.dismissed), of: turn, in: key)
            return nil
        } catch {
            let reason = error.localizedDescription
            let known = await syncRequests(key)
            if Self.wasDecided(reason) { return Self.decidedElsewhere }
            guard self.request(turn, in: key)?.status == .open else { return nil }
            return known ? "Not dismissed: " + reason : Self.unconfirmed(reason)
        }
    }
}
