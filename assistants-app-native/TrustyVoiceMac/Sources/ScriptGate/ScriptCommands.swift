import Foundation

/// "begin transcription" in `TrustyVoice.sdef`. This build only answers: it does not look at the file, not even at its
/// name, and starts nothing.
@objc(TVBeginTranscription) public final class BeginTranscription: NSScriptCommand {
    override public func performDefaultImplementation() -> Any? {
        let answer = Self.answer(closing: {
            // Cocoa runs commands on the main thread.
            Thread.isMainThread && MainActor.assumeIsolated { EventGate.close() }
        }, caller: { CallerCheck.identity(of: appleEvent) })
        scriptErrorNumber = answer.rawValue
        scriptErrorString = answer.line
        return nil
    }

    /// The gate is closed again at each call, before anything else, so that a handler that came later is replaced.
    static func answer(closing close: () -> Bool, caller: () -> CallerIdentity?) -> GateAnswer {
        let isClosed = close()
        return GateAnswer(caller(), isClosed: isClosed)
    }
}

/// Why: with a dictionary, Cocoa may also answer the general events for reading, changing, counting and making things of an
/// app, although the dictionary has none of them.
/// What: takes these events from Cocoa, and answers that they are not handled. Other events, such as "quit", stay as they
/// were. Cocoa puts its own handlers for get and set there when it loads the dictionary, which it otherwise does at the
/// first event (measured). So the dictionary is loaded first. Without the dictionary the refusals are there too, but the gate
/// does not count as closed, and the command then identifies nobody.
/// Test: `EventGateTests`; in an app `scripts/script-gate-check.sh`.
@MainActor public final class EventGate: NSObject {
    private static let gate = EventGate()
    /// get, set, count, make, delete, move, duplicate, exists, save and close.
    nonisolated static let closedEvents: [FourCharCode] = [
        fourCharacters("getd"), fourCharacters("setd"), fourCharacters("cnte"), fourCharacters("crel"), fourCharacters("delo"),
        fourCharacters("move"), fourCharacters("clon"), fourCharacters("doex"), fourCharacters("save"), fourCharacters("clos")]
    nonisolated static let notHandled: Int32 = -1708

    /// Whether the gate is closed. Call it before and after macOS has started the app, in case that puts handlers there too.
    @discardableResult public static func close() -> Bool {
        close(load: loadDictionary) { event in
            NSAppleEventManager.shared().setEventHandler(
                gate, andSelector: #selector(refuse(_:reply:)), forEventClass: fourCharacters("core"), andEventID: event)
        }
    }

    /// The last handler for an event wins, so the refusals come after the dictionary.
    static func close(load: @MainActor () -> Bool, refuse: @MainActor (FourCharCode) -> Void) -> Bool {
        let isLoaded = load()
        for event in closedEvents { refuse(event) }
        return isLoaded
    }

    /// The first use of the registry loads the dictionary of the app. It is there when it has our command.
    private static func loadDictionary() -> Bool {
        NSScriptSuiteRegistry.shared().commandDescription(
            withAppleEventClass: fourCharacters("TVsc"), andAppleEventCode: fourCharacters("Begn")) != nil
    }

    @objc func refuse(_ event: NSAppleEventDescriptor, reply: NSAppleEventDescriptor) {
        // No reply is wanted then.
        guard reply.descriptorType != fourCharacters("null") else { return }
        reply.setParam(NSAppleEventDescriptor(int32: Self.notHandled), forKeyword: fourCharacters("errn"))
    }
}
