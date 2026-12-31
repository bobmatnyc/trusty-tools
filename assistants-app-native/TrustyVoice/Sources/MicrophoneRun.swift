import Foundation
import Observation

/// Whether the microphone is open, as far as the app knows.
enum MicrophoneState: Equatable {
    case closed, opening, open, closing
    /// The system took the microphone. The run goes on when it is given back.
    case paused
    /// The package could not confirm that the microphone was released.
    case uncertain

    var isRunning: Bool { self != .closed && self != .uncertain }
}

/// Why: all modes start, stop and end in the same way, and the screen must always show the microphone.
/// What: one run at a time of a stream of package events. Only `start` opens anything, and the app calls
/// it only for a tap. A stop at any moment of the start is honoured. A doubt about the microphone lasts
/// until a later run has opened and closed it.
/// Test: `MicrophoneRunTests`, `theLogNamesTheCauseOfEachEnd`
@MainActor @Observable
final class MicrophoneRun {
    private(set) var state = MicrophoneState.closed { didSet { whenChanged(state) } }
    @ObservationIgnored var whenChanged: @MainActor (MicrophoneState) -> Void = { _ in }
    /// Why a start is refused now, if it is. A meeting is not ended by a start elsewhere.
    @ObservationIgnored var refusal: @MainActor () -> (any Error)? = { nil }
    /// Runs before each start; the app stops the other modes here.
    @ObservationIgnored var beforeStart: @MainActor () async -> Void = {}
    /// Runs when a run has opened the microphone and closed it cleanly.
    @ObservationIgnored var whenReleased: @MainActor () -> Void = {}
    /// Gets the start, the refusal and the cause of the end of each run, for the audio log.
    @ObservationIgnored var note: @MainActor (String) -> Void = { _ in }
    @ObservationIgnored private var stopCause: String?
    @ObservationIgnored private var wasOpened = false
    @ObservationIgnored private var isDoubtful = false
    @ObservationIgnored private var number = 0
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var preparing: Task<Void, any Error>?
    @ObservationIgnored private var requestStop: @MainActor () async -> Void = {}

    /// `open` returns the events, `stop` asks the package to end them. `handle` must call `opened` and
    /// `closed`. `failed` gets the reason when there is no run, or when the events ended without an outcome.
    /// `prepare` runs first, with the microphone still closed. Its error ends the start, and a stop cancels its task.
    func start<Event: Sendable>(prepare: @escaping @MainActor () async throws -> Void = {},
                                open: @escaping @MainActor () async throws -> AsyncStream<Event>,
                                stop: @escaping @MainActor () async -> Void,
                                handle: @escaping @MainActor (Event) -> Void,
                                failed: @escaping @MainActor (any Error) -> Void) {
        guard !state.isRunning else { return }
        if let error = refusal() {
            note("Refused to start: \(AudioLog.name(of: error)).")
            failed(error)
            return
        }
        state = .opening
        wasOpened = false
        stopCause = nil
        requestStop = stop
        number += 1
        let current = number
        task = Task {
            await beforeStart()
            if state == .opening {
                let preparing = Task { try await prepare() }
                self.preparing = preparing
                do { try await preparing.value } catch {
                    // After a stop in the meantime the user expects no message.
                    let isStopped = state != .opening
                    closed(isReleased: true, cause: error)
                    if !isStopped { failed(error) }
                    return
                }
            }
            guard state == .opening else { closed(isReleased: true); return }
            do {
                let events = try await open()
                // A stop that came before the package had started found nothing to end there.
                if state == .closing { Task { await stop() } }
                for await event in events { handle(event) }
                // After `closed` the user may already have started the next run.
                if number == current, state.isRunning {
                    closed(isReleased: false, cause: LostRun())
                    failed(LostRun())
                }
            } catch {
                closed(isReleased: true, cause: error)
                failed(error)
            }
        }
    }

    /// The package reports that the microphone is open, or open again. It may not hear anything yet.
    func opened() {
        if !wasOpened { note("The microphone is open.") }
        wasOpened = true
        if state == .opening || state == .paused { state = .open }
    }

    func paused() {
        guard state == .open else { return }
        state = .paused
        note("The system paused the microphone.")
    }

    /// The package reports the end. `isReleased` is false when it could not release the microphone.
    /// `cause` is the error that ended it, if one did.
    func closed(isReleased: Bool, cause: (any Error)? = nil) {
        let causes = [stopCause, cause.map { "error \(AudioLog.name(of: $0))" }].compactMap { $0 }
        note("Listening ended: \(causes.isEmpty ? "no cause was given" : causes.joined(separator: "; "))."
            + (isReleased ? "" : " The microphone may still be on."))
        if !isReleased {
            isDoubtful = true
        } else if wasOpened {
            isDoubtful = false
            whenReleased()
        }
        state = isDoubtful ? .uncertain : .closed
    }

    /// Another mode has opened and closed the microphone, so nothing of this one is left open.
    func clearDoubt() {
        isDoubtful = false
        if state == .uncertain { state = .closed }
    }

    /// Returns after the run has ended. The first `cause` goes to the audio log.
    func stop(because cause: String = "Stop was tapped") async {
        guard state.isRunning else { return }
        let running = task
        if state != .closing {
            stopCause = cause
            state = .closing
            preparing?.cancel()
            await requestStop()
        }
        await running?.value
    }
}

/// The package ended its events without saying why.
struct LostRun: LocalizedError {
    var errorDescription: String? { "Listening ended unexpectedly. Close the app if the microphone stays on." }
}
