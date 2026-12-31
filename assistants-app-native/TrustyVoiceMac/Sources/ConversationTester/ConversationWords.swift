import Foundation

/// The buttons of the conversation. There is one Start and one Stop.
enum ConversationButton: Equatable, Sendable {
    case start, stop, useCode, pair, cancelPairing

    var title: String {
        switch self {
        case .start: "Start"
        case .stop: "Stop"
        case .useCode: "Continue"
        case .pair: "Pair with Touch ID"
        case .cancelPairing: "Cancel"
        }
    }

    var symbol: String? {
        switch self {
        case .start: "mic.fill"
        case .stop: "stop.fill"
        case .pair: "touchid"
        case .useCode, .cancelPairing: nil
        }
    }
}

/// Why: the user must know at every moment whether the microphone is open, what happens, and which text did not go out.
/// What: the words, the buttons and the form of each state, apart from the drawing.
/// Test: `ConversationStateTests`
extension ConversationState {
    enum Page: Equatable, Sendable { case pairing, beforeStart, running }

    /// An open microphone always gets the page with Stop.
    var page: Page {
        switch phase {
        case .needsPairing: isMicrophoneOpen ? .running : .pairing
        case .off, .error: isMicrophoneOpen ? .running : .beforeStart
        case .opening, .listening, .waiting, .speaking, .pausedByOtherApp, .closing: .running
        }
    }

    var buttons: [ConversationButton] {
        switch page {
        case .beforeStart: [.start]
        case .running: [.stop]
        case .pairing:
            switch pairing {
            case .approval: [.cancelPairing]
            case .enterCode: canUseTouchID ? [.useCode] : []
            case .confirm: canUseTouchID ? [.pair, .cancelPairing] : [.cancelPairing]
            }
        }
    }

    /// Stop was pressed already, and the microphone is closing.
    var isStopEnabled: Bool { phase != .closing }

    // MARK: What happens now

    var title: String {
        switch phase {
        case .needsPairing: "Not paired"
        case .off: "Off"
        case .opening: "Opening the microphone…"
        case .listening: "Listening"
        case .waiting: "Thinking"
        case .speaking: "Speaking"
        case .pausedByOtherApp: "Paused: another app is recording"
        case .closing: "Closing the microphone…"
        case .error: "Not running"
        }
    }

    /// One line below the title.
    var detail: String? {
        switch phase {
        case .needsPairing, .off, .closing: nil
        case .opening: "Speak when it says “Listening”. Touch ID may be asked for first."
        case .listening: "Speak, then pause. The pause sends your words."
        case .waiting: "The assistant is working on its answer."
        case .speaking: "Speak over it to stop the answer."
        case .pausedByOtherApp: "What you say now is not sent."
        case .error(let sentence): Self.sentence(sentence)
        }
    }

    /// Another form for each state that can follow the one before, so that colour is never needed.
    var symbol: String {
        switch phase {
        case .needsPairing: "link"
        case .off: "power"
        case .opening, .closing: "hourglass"
        case .listening: "waveform"
        case .waiting: "ellipsis.bubble"
        case .speaking: "speaker.wave.2.fill"
        case .pausedByOtherApp: "pause.fill"
        case .error: "exclamationmark.triangle.fill"
        }
    }

    var microphoneWords: String { isMicrophoneOpen ? "Microphone open" : "Microphone closed" }
    var microphoneSymbol: String { isMicrophoneOpen ? "mic.fill" : "mic.slash.fill" }

    /// The whole state for VoiceOver.
    var spokenState: String {
        ([microphoneWords, title].map(Self.sentence) + [detail].compactMap { $0 }).joined(separator: " ")
    }

    static let meterBars = 5
    /// How many bars of the meter are full.
    var fullBars: Int {
        guard isMicrophoneOpen, level.isFinite else { return 0 }
        return Int((min(max(level, 0), 1) * Double(Self.meterBars)).rounded(.up))
    }

    /// Nothing without a figure that makes sense.
    var costLine: String? {
        guard let cost, cost.turns > 0, cost.dollars.isFinite, cost.dollars > 0 else { return nil }
        let turns = cost.turns == 1 ? "1 turn" : "\(cost.turns) turns"
        let amount = cost.dollars < 0.01 ? "less than US$0.01"
            : "about US$" + String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), cost.dollars)
        return "\(turns). Estimate, not a bill: \(amount)."
    }

    /// A reason from elsewhere, with a full stop at its end.
    static func sentence(_ text: String) -> String {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let last = text.last, !".!?…".contains(last) else { return text }
        return text + "."
    }
}

extension ConversationState.Turn {
    var name: String { speaker == .user ? "You" : "Assistant" }

    var line: String? {
        switch mark {
        case nil: nil
        case .ownVoice: "Not sent: this may be my own voice."
        case .notSent(let reason): ConversationState.sentence("Not sent. \(reason)")
        case .notConfirmed:
            "Not confirmed: the connection failed while this was sent. The assistant may have it. It is not sent again. Look in Trusty Assistants before you repeat it."
        case .stopped: "Stopped before its end."
        case .marinUnavailable(let reason):
            "Marin is unavailable: \(ConversationState.sentence(reason)) The answer is written here."
        case .notSpokenToEnd: "Not spoken to its end. The answer is written here."
        }
    }

    var markSymbol: String {
        switch mark {
        case .ownVoice, .notSent: "xmark.circle"
        case .notConfirmed: "questionmark.circle"
        case .stopped: "stop.circle"
        case .marinUnavailable, .notSpokenToEnd, nil: "speaker.slash"
        }
    }

    var spoken: String {
        ([ConversationState.sentence("\(name): \(text)")] + [line].compactMap { $0 }).joined(separator: " ")
    }
}

/// The longer texts of the view.
enum ConversationTexts {
    static let beforeTitle = "Before you start"
    /// Where the sound and the texts go, and what it costs. Start stands below these lines only.
    static let before = [
        "Your speech is turned into text on this Mac. The recording of your voice stays here and is not saved.",
        "The text of each turn goes to your assistant and to the provider of its model. The assistant can use its tools.",
        "The text of each answer goes to OpenAI, which makes the voice Marin, an AI voice.",
        "The conversation is saved in Trusty Assistants, as a new chat with your default assistant.",
        "It costs money. Measured: about 8 to 12 US cents per turn."
    ]
    static let noTurns = "Your words and the answers are shown here."
    static let lastTitle = "Last conversation"
    static let lastNote = "Gone from here at the next Start or when you quit. The chat stays in Trusty Assistants."

    static let pairingTitle = "Pair Trusty Voice with your assistants"
    static let pairingAllows = "Pairing allows this app to send the text of your turns to your assistants on your Mac, and to get their answers and the voice Marin. It gets a key of its own that stays on this Mac."
    static let codeSource = "In Trusty Assistants, open Workspace, Settings, Paired devices, and choose Pair device. Copy the pairing link there and paste it here. It works for 5 minutes and for one device."
    static let codeLabel = "Pairing code or link"
    static let touchIDNext = "Next step: Touch ID."
    static let revoke = "To take the pairing back: in Trusty Assistants, open Workspace, Settings, Paired devices, and choose Revoke for this device."
    static let noTouchID = "Touch ID cannot be used on this Mac now, so Trusty Voice cannot be paired. Open the lid, or connect a keyboard with Touch ID, and set up a fingerprint in System Settings, Touch ID & Password. A password is not enough."

    static func confirm(_ address: String) -> String {
        "Pair with \(address)? This address gets the text of your turns. Go on only if you made the code yourself just now."
    }
    static func approval(_ fingerprint: String) -> String {
        "Now approve it in Trusty Assistants, under Paired devices, but only if you see the same characters there: \(fingerprint)"
    }
}
