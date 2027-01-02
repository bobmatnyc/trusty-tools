import Foundation

/// The buttons of the conversation. There is one Start and one Stop.
enum ConversationButton: Equatable, Sendable {
    case start, stop, useCode, pair, cancelPairing, unlock, removePairing, tryAgain, headphones, noInterruption

    var title: String {
        switch self {
        case .start: "Start"
        case .stop: "Stop"
        case .useCode: "Continue"
        case .pair: "Pair with Touch ID"
        case .cancelPairing: "Cancel"
        case .unlock: "Unlock with Touch ID"
        case .removePairing: "Remove Pairing"
        case .tryAgain: "Try Again"
        case .headphones: "I Use Headphones"
        case .noInterruption: "Go On Without Interruption"
        }
    }

    var symbol: String? {
        switch self {
        case .start: "mic.fill"
        case .stop: "stop.fill"
        case .pair, .unlock: "touchid"
        case .tryAgain: "arrow.clockwise"
        case .headphones: "headphones"
        case .useCode, .cancelPairing, .removePairing, .noInterruption: nil
        }
    }
}

/// Why: the user must know at every moment whether the microphone is open, what happens, and which text did not go out.
/// What: the words, the buttons and the form of each state, apart from the drawing.
/// Test: `ConversationStateTests`
extension ConversationState {
    enum Page: Equatable, Sendable { case pairing, link, beforeStart, running }

    /// An open microphone always gets the page with Stop.
    var page: Page {
        switch phase {
        case .needsPairing: isMicrophoneOpen ? .running : .pairing
        case .locked, .connecting, .revoked: isMicrophoneOpen ? .running : .link
        case .off, .error: isMicrophoneOpen ? .running : .beforeStart
        case .opening, .listening, .waiting, .speaking, .pausedByOtherApp, .closing: .running
        }
    }

    var buttons: [ConversationButton] {
        switch page {
        case .beforeStart: isPaired ? startButtons + [.removePairing] : startButtons
        case .link:
            switch phase {
            case .connecting: [.cancelPairing]
            case .locked where canUseTouchID: [.unlock, .removePairing]
            default: [.removePairing]
            }
        case .running: [.stop]
        case .pairing:
            switch pairing {
            case .approval: [.cancelPairing]
            case .enterCode: canUseTouchID ? [.useCode] : []
            case .confirm: canUseTouchID ? [.pair, .cancelPairing] : [.cancelPairing]
            }
        }
    }

    private var startButtons: [ConversationButton] { offersEchoChoice ? [.tryAgain, .headphones, .noInterruption] : [.start] }

    /// As long as the microphone is open, Stop can be pressed again.
    var isStopEnabled: Bool { phase != .closing || isMicrophoneOpen }

    // MARK: What happens now

    var title: String {
        switch phase {
        case .needsPairing: "Not paired"
        case .locked: "Locked"
        case .connecting: "Connecting…"
        case .revoked: "No longer accepted"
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
        case .needsPairing: page == .pairing ? pairingDetail : nil
        case .locked: canUseTouchID ? "Unlock with Touch ID, then press Start." : ConversationTexts.noTouchID
        case .connecting: "Touch ID comes first, then the way to your assistant."
        case .revoked: "Trusty Assistants no longer accepts Trusty Voice. Remove the pairing, then pair again with a new link."
        case .off, .closing: nil
        case .opening: "Speak when it says “Listening”."
        case .listening: "Speak, then pause. The pause sends your words."
        case .waiting: "The assistant is working on its answer."
        case .speaking: canInterrupt ? "Speak over it to stop the answer." : "Wait for its end, then speak. Speaking over it does nothing now."
        case .pausedByOtherApp: "What you say now is not sent."
        case .error(let sentence): Self.sentence(sentence)
        }
    }

    /// Why: the list of what pairing allows is longer than the window, and the head never scrolls.
    /// What: whether pairing is possible, or why not, and what stands below the list.
    /// Test: `theHeadSaysWhetherPairingIsPossible`, `theFirstScreenOfThePairingSaysWhetherItIsPossible`
    private var pairingDetail: String {
        switch (pairing, canUseTouchID) {
        case (.enterCode, true): ConversationTexts.pairNow
        case (.enterCode, false): "\(ConversationTexts.noTouchID) \(ConversationTexts.fieldLater)"
        case (.confirm, true): ConversationTexts.addressBelow
        case (.confirm, false): ConversationTexts.noTouchID
        case (.approval, _): ConversationTexts.charactersBelow
        }
    }

    /// Another form for each state that can follow the one before, so that colour is never needed.
    var symbol: String {
        switch phase {
        case .needsPairing: "link"
        case .locked: "lock.fill"
        case .connecting: "touchid"
        case .revoked: "xmark.shield.fill"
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

    /// What VoiceOver says without being asked: an error, also while the microphone is still open.
    var announcement: String? {
        if case .error = phase { spokenState } else { nil }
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

    /// Where the sound and the texts go, and what it costs. Start stands below these lines only.
    var linesBeforeStart: [String] {
        let price = centsPerTurn.map { " Estimated: about \($0.lowerBound) to \($0.upperBound) US cents per turn." } ?? ""
        return ConversationTexts.before + ["It costs money." + price, ConversationTexts.limit(dailyLimit)]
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
        case .noAnswer(let reason): ConversationState.sentence("Sent, but no whole answer came. \(reason)")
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
        case .notConfirmed, .noAnswer: "questionmark.circle"
        case .stopped: "stop.circle"
        case .marinUnavailable, .notSpokenToEnd, nil: "speaker.slash"
        }
    }

    var spoken: String {
        ([ConversationState.sentence("\(name): \(text)")] + [line].compactMap { $0 }).joined(separator: " ")
    }
}

/// One point in the list of what pairing allows.
struct PairingPoint: Equatable, Sendable {
    let name: String
    let text: String
    var line: String { "\(name): \(text)" }
}

/// The longer texts of the view.
enum ConversationTexts {
    static let beforeTitle = "Before you start"
    /// The part of `linesBeforeStart` that is always the same.
    static let before = [
        "Your speech is turned into text on this Mac. The recording of your voice stays here and is not saved.",
        "The text of each turn goes to your assistant and to the provider of its model. The assistant can use its tools.",
        "The text of each answer goes to OpenAI, which makes the voice Marin, an AI voice.",
        "The conversation is saved in Trusty Assistants, in a chat with your default assistant. Each Start continues it until you quit Trusty Voice or pair again."
    ]
    static func limit(_ dollars: Double?) -> String {
        var amount = "a daily limit for the Marin voice"
        if let dollars, dollars.isFinite, dollars > 0 {
            let format = dollars == dollars.rounded() ? "%.0f" : "%.2f"
            amount = "$" + String(format: format, locale: Locale(identifier: "en_US_POSIX"), dollars) + " of Marin voice in one day"
        }
        return "New conversations stop after \(amount), on all your devices together. A running conversation may finish."
    }
    static let echoChoice = "The echo removal of macOS did not start, so the app could hear itself."
    static let headphonesHelp = "The app does not remove its own voice. Without headphones it would hear itself."
    static let removeTitle = "Remove the pairing from this Mac?"
    static let noTurns = "Your words and the answers are shown here."
    static let lastTitle = "Last conversation"
    static let lastNote = "Gone from here at the next Start or when you quit. The chat stays in Trusty Assistants."

    static let pairingTitle = "Pair Trusty Voice with your assistants"
    /// #14807: the one text on what pairing allows. Check it again when the gateway changes its routes for a paired device:
    /// `routes` in gateway.py, mobile_gateway.py and phone_reads.py.
    static let pairingIntro = "Pairing makes Trusty Voice a device of its own, like a paired iPhone. Its key has the same access as your iPhone:"
    static let pairingAllows = [
        PairingPoint(name: "Read", text: "every saved chat of every assistant in Trusty Assistants, and each assistant's instructions."),
        PairingPoint(name: "Chats", text: "start, branch, rename and delete them, move them into your projects, and accept or remove a suggested project."),
        PairingPoint(name: "Messages", text: "send messages and files to your assistants, which can use their tools. These messages count as yours, so a \"yes\" sent with this key approves an action or a memory change."),
        PairingPoint(name: "Answers", text: "cancel and rate answers, answer or dismiss questions, and run a Shortcut that an assistant asks for."),
        PairingPoint(name: "Marin and services", text: "use the Marin voice within your daily limit, start the background service of an assistant on the Mac, and get single questions signed for one fixed model, for assistants that are set up for it (by default one)."),
        PairingPoint(name: "About you", text: "read your profile with email and location, what your assistants and Marin have cost, and which accounts your assistants are signed in to."),
        PairingPoint(name: "Only with a switch in Paired Devices, both off at first", text: "read and edit workspace files and download files from chats; read the knowledge of an assistant, which is not its memory.")
    ]
    static let pairingLimits = "The key itself cannot change your settings, browse the memory of your assistants, or pair or remove devices. Your assistants still use what they remember when they answer, and a message can ask an assistant to make a change, which a \"yes\" then approves."
    static let pairingUse = "Trusty Voice uses the key only to open a chat with your default assistant, which it continues until you quit Trusty Voice or pair again, to send your turns, to read and cancel its answers, to get their sound, to start and end the conversation with the Marin voice, and to check the daily limit. It does not send a spoken \"yes\" or a spoken decline: you approve or decline actions in Trusty Assistants. The key stays in the Secure Enclave of this Mac and works only with Touch ID."
    /// All of it, one line for each part.
    static let pairingAccess = ([pairingIntro] + pairingAllows.map(\.line) + [pairingLimits, pairingUse]).joined(separator: "\n")
    static let codeSource = "In Trusty Assistants, open Workspace, Settings, Paired devices, and choose Pair device. Copy the pairing link there and paste it here. It works for 5 minutes and for one device."
    static let codeLabel = "Pairing code or link"
    static let touchIDNext = "Next step: Touch ID here. Then you approve this device with Touch ID in Trusty Assistants on this Mac."
    static let revoke = "To take the pairing back: in Trusty Assistants, open Workspace, Settings, Paired devices, and choose Revoke for this device."
    static let noTouchID = "Touch ID cannot be used on this Mac now, and Trusty Voice pairs and connects with Touch ID only. Open the lid, or connect a keyboard with Touch ID, and set up a fingerprint in System Settings, Touch ID & Password. After too many wrong tries, lock this Mac and unlock it with the password."

    // In the head of the page, above the list of what pairing allows.
    static let pairNow = "You can pair now with Touch ID. Scroll down: first comes what pairing allows, then the field for the code."
    static let fieldLater = "What pairing allows stands below. The field for the code comes after it when Touch ID can be used."
    static let addressBelow = "The code is read. Check the address below the list, then pair with Touch ID."
    static let charactersBelow = "Now approve this device in Trusty Assistants. The characters to compare stand below the list."

    static func confirm(_ address: String) -> String {
        "Pair with \(address)? This address gets the text of your turns. Go on only if you made the code yourself just now."
    }
    static func approval(_ fingerprint: String) -> String {
        "Now approve it with Touch ID in Trusty Assistants on this Mac, under Paired devices, but only if you see the same characters there: \(fingerprint)"
    }
}

/// Why: a pairing link is a secret for 5 minutes, and nobody can see at the link when it was made.
/// What: the pasted link. It goes when it is used, when its field goes, and `life` after the first character.
/// Test: `aPastedLinkGoesWithItsField`, `aPastedLinkIsTakenOnce`
struct PastedLink: Equatable, Sendable {
    static let life = Duration.seconds(60)
    var text = ""

    /// Nil without a link. Afterwards the field is empty.
    mutating func take() -> String? {
        let link = text.trimmingCharacters(in: .whitespacesAndNewlines)
        text = ""
        return link.isEmpty ? nil : link
    }

    /// The field is not on the page, for example because Touch ID cannot be used any more.
    mutating func drop(ifUselessIn state: ConversationState) {
        if state.page != .pairing || !state.buttons.contains(.useCode) { text = "" }
    }
}
