import Foundation

/// The reply stream broke off, or did not open, without a word from the server about the turn, which can still be running there.
/// Test: `testLostStreamIsReadAgainAndAFailedTurnIsNot`, `testStreamThatDoesNotOpenIsReadAgain`.
struct LostStream: LocalizedError {
    var errorDescription: String? { "The reply stream ended early. Reload the conversation to check its saved reply." }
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
