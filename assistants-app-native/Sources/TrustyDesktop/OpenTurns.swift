import Foundation

/// The Mac started the turn, and its reply stream broke off or is gone; the turn can still be running there.
/// Test: `testLostStreamIsReadAgainAndAFailedTurnIsNot`, `testClaimedTurnIsReadAndNotCancelled`.
struct LostStream: LocalizedError {
    var errorDescription: String? { "The reply stream ended early. Reload the conversation to check its saved reply." }
}

/// The Mac stored the message, but no stream opened, so the turn never ran.
struct UnopenedStream: LocalizedError {
    static let message = "The Mac didn’t start this reply. Your message is saved in this conversation. Send it again to retry."
    var errorDescription: String? { Self.message }
}

extension ChatAPI {
    /// No new try starts later than this after the first one.
    static let openLimit: Duration = .seconds(60)

    /// Why: the Mac only stores a posted message; the stream request starts the work (`_stream` in ta-chat's
    /// server.py). A request that the gateway could not forward, or that met a busy renewal, leaves the turn
    /// waiting for good (#13125).
    /// What: opens the stream, and after a refusal that can pass opens the same one again after each of
    /// `streamPauses`. Each try is signed anew, so the sign-in window refuses it after the cap or a lock; no
    /// further try starts while the app is away. Nil: the Mac gave this stream out before (410), so the turn runs or
    /// ran. Throws `UnopenedStream` when it never opened. A request that a lock or the caller cut keeps its own
    /// error, because it may have arrived.
    /// Test: `testStreamThatOpensAtTheSecondTryRunsOnce`, `testStreamThatNeverOpensKeepsItsErrorAndIsCancelled`,
    /// `testClaimedTurnIsReadAndNotCancelled`, `testNoTryAfterALockTheCapOrWhileAway`, `testBusyRenewalOpensTheStreamAgain`.
    func openStream(_ request: URLRequest) async throws -> URLSession.AsyncBytes? {
        let deadline = ContinuousClock.now + Self.openLimit
        var pauses = streamPauses[...]
        while true {
            do {
                let (bytes, response) = try await session.transport.bytes(for: session.signed(request))
                let code = (response as? HTTPURLResponse)?.statusCode ?? 0
                if code == 200 { return response.mimeType == "text/event-stream" ? bytes : nil }
                if code == 410 { return nil }
                guard code == 429 || code >= 500 else { throw UnopenedStream() }
            } catch is SignInExpiry { // Nothing was signed.
                throw UnopenedStream()
            } catch is ChatError { // The Mac was too busy to renew the session.
            } catch let error as URLError where error.code != .cancelled {}
            guard let pause = pauses.popFirst(), ContinuousClock.now < deadline else { throw UnopenedStream() }
            try await Task.sleep(for: pause)
            guard !session.authority.isAway else { throw UnopenedStream() }
        }
    }
}

extension ChatStore {
    /// What a view reads again for: another conversation, a lost stream, or a return to the app.
    struct Reading: Equatable { let key: ThreadKey?; let count: Int }
    var reading: Reading { Reading(key: selection, count: rereads) }

    /// The app is back inside its sign-in window: the selected thread is read again.
    func reread() { rereads += 1 }

    /// Why: a turn goes on at the Mac when its stream is lost, and its reply must still show (#13125).
    /// What: after a lost stream, notes the turn as open and asks for a new read. A turn that the
    /// server reported as failed keeps its message, and a lock leaves the read to the next session.
    /// Test: `testLostStreamIsReadAgainAndAFailedTurnIsNot`.
    func lost(_ error: any Error, in key: ThreadKey) {
        guard !closed, let turn = currentTurn(in: key), error is LostStream || error is URLError,
              (error as? URLError)?.code != .cancelled else { return }
        openTurns[key] = turn
        rereads += 1
    }

    /// Why: a turn that never started must not wait for a reply that cannot come (#13125).
    /// What: notes the turn beside the drafts, so the note outlives a lock, and cancels it at the Mac. An answer
    /// to a question is not for here: its sender takes it back (`post` in OwnerRequestAnswer.swift).
    /// Test: `testStreamThatNeverOpensKeepsItsErrorAndIsCancelled`.
    func notStarted(_ error: any Error, in key: ThreadKey) async {
        guard error is UnopenedStream, let turn = currentTurn(in: key), !stopping.contains(key) else { return }
        draftBox.unopened[key, default: []].insert(turn)
        await takeBack([turn], in: key)
    }

    /// Cancels turns that never started. A failure leaves the note, and the next read tries again.
    /// A turn that turns out to have run is read instead.
    func takeBack(_ turns: [String], in key: ThreadKey) async {
        for turn in turns where !closed {
            guard let receipt = try? await api.stop(turn, in: key), receipt.turn_id == turn,
                  receipt.state == "done" || receipt.state == "failed" else { continue }
            draftBox.unopened[key]?.remove(turn)
            errors[key] = LostStream().errorDescription
            rereads += 1
        }
    }

    /// Shows a thread as the Mac has it. A turn that never started shows no "Awaiting", is not waited for, and
    /// keeps its error while it is the last one. Returns the turns of that kind that are still to cancel.
    /// Test: `testStreamThatNeverOpensKeepsItsErrorAndIsCancelled`, `testNoTryAfterALockTheCapOrWhileAway`.
    func show(_ history: ChatAPI.History, in key: ThreadKey) -> [String] {
        let noted = draftBox.unopened[key] ?? []
        let turns = history.turns.filter { noted.contains($0.turn_id) && ($0.state == "open" || $0.state == "interrupted") }
        let unopened = Set(turns.map(\.turn_id))
        draftBox.unopened[key] = unopened.isEmpty ? nil : unopened
        messages[key] = history.messages.filter { row in !unopened.contains { row.id == $0 + ".status" } }
        openTurns[key] = history.turns.last(where: { $0.state == "open" && !unopened.contains($0.turn_id) })?.turn_id
        errors[key] = unopenedError(in: key)
        return turns.filter { $0.state == "open" }.map(\.turn_id)
    }

    func unopenedError(in key: ThreadKey) -> String? {
        guard let last = messages[key]?.last(where: { $0.posted == nil }), let noted = draftBox.unopened[key],
              noted.contains(where: { last.id == $0 || last.id == $0 + ".user" }) else { return nil }
        return UnopenedStream.message
    }

    /// Why: a turn that was running at a lock or at a lost stream finishes at the Mac (#13125 B-2.6).
    /// What: reads the thread once, then again every `pause` while its last read shows an open turn, for
    /// at most `limit`. It reads one thread, the selected one; every other thread is read when it is chosen.
    /// It never opens the stream again, because the Mac streams a turn only once.
    /// Test: `testOpenTurnIsReadUntilItsReplyIsSaved`, `testFollowEndsAtItsLimit`.
    func follow(_ key: ThreadKey, pause: Duration = .seconds(3), limit: Duration = .seconds(600)) async {
        let deadline = ContinuousClock.now + limit
        while !Task.isCancelled, !closed, selection == key {
            await load(key) // Does nothing while a turn streams here.
            guard openTurns[key] != nil, ContinuousClock.now < deadline else { return }
            do { try await Task.sleep(for: pause) } catch { return }
        }
    }
}
