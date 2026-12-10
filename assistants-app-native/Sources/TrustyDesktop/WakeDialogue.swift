import Combine
import SwiftUI

/// A recognizer can finalize "Hey Trusty" before the user starts the question.
struct WakeUtterance {
    private(set) var awake = false
    private var needsPrefix = true
    private(set) var words = ""

    private(set) var originalDraft = ""
    var composedDraft: String {
        if originalDraft.isEmpty { return words }
        if words.isEmpty { return originalDraft }
        return originalDraft + (originalDraft.last?.isWhitespace == true ? "" : " ") + words
    }

    mutating func updateDraft(with hypothesis: String, current: String, final: Bool = false) -> String? {
        let owned = current == composedDraft
        let previouslyAwake = awake
        transcribe(hypothesis, final: final)
        if !previouslyAwake && awake {
            if !owned { originalDraft = current }
            inviteFollowUp()
            return composedDraft
        }
        return owned ? composedDraft : nil
    }

    private static let prefixPattern = #"(?i)^\s*hey[\s\p{P}]+(?:trusty|trustee)\b[\s\p{P}]*"#

    // Apple can keep room conversation and a later invocation in one result.
    // A fresh spoken phrase may start after a pause within that result.
    static func addressedText(_ text: String, afterPausesAt offsets: [Int]) -> String? {
        let full = text as NSString
        for offset in [0] + offsets where offset >= 0 && offset < full.length {
            let candidate = full.substring(from: offset)
            if candidate.range(of: prefixPattern, options: .regularExpression) != nil { return candidate }
        }
        return nil
    }

    mutating func transcribe(_ text: String, final: Bool = false) {
        if let prefix = text.range(of: Self.prefixPattern, options: .regularExpression) {
            awake = true
            var remainder = String(text[prefix.upperBound...])
            while let repeated = remainder.range(of: Self.prefixPattern, options: .regularExpression) {
                remainder = String(remainder[repeated.upperBound...])
            }
            // Apple may echo the incomplete name after recognizing the full invocation.
            words = !final && remainder.lowercased() == "trust" ? "" : remainder
        } else if needsPrefix {
            awake = false
            words = ""
        } else {
            words = text
        }
        words = words.trimmingCharacters(in: .whitespacesAndNewlines)
        if !final && !words.isEmpty {
            let tokens = words.lowercased().split { !$0.isLetter }.joined(separator: " ")
            if !tokens.isEmpty && ["hey trusty", "hey trustee"].contains(where: { $0.hasPrefix(tokens) }) {
                words = ""
            }
        }
    }

    static func excludingEcho(_ text: String, alternatives: [String], playback: String) -> String {
        let cleaned = excludingEcho(text, playback: playback)
        guard !cleaned.isEmpty, !playback.isEmpty, cleaned == text,
              text.split(whereSeparator: \.isWhitespace).count <= 3 else { return cleaned }
        // Apple can rank a short homophone above the exact words coming out of the speaker.
        for candidate in alternatives {
            let count = candidate.split(whereSeparator: \.isWhitespace).count
            if (2...3).contains(count), excludingEcho(candidate, playback: playback).isEmpty { return "" }
        }
        return cleaned
    }

    /// Remove a leading run of playback words picked up by the microphone.
    static func excludingEcho(_ transcript: String, playback: String) -> String {
        guard !playback.isEmpty else { return transcript }
        func normalized(_ word: Substring) -> String {
            let token = word.lowercased().filter { $0.isLetter || $0.isNumber }
            let digits = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]
            if token.count == 1, let digit = Int(token) { return digits[digit] }
            return token
        }
        let words = transcript.split(whereSeparator: { $0.isWhitespace })
        let echo = playback.split(whereSeparator: { $0.isWhitespace }).map(normalized)
        let tokens = words.map(normalized)
        guard !tokens.isEmpty else { return "" }
        // Short speaker bleed can be recognized as a repeated, clipped word
        // (for example “read read” while Marin says “ready”).
        if tokens.count <= 3, let first = tokens.first, first.count >= 3,
           tokens.allSatisfy({ $0 == first }), echo.contains(where: {
               $0 == first || ($0.count == first.count + 1 && $0.hasPrefix(first))
           }) { return "" }

        // Align a prefix even when the recognizer drops, repeats, or substitutes
        // a word inside Marin's sentence. Require matching words after a gap so
        // a new question at the boundary stays intact.
        func overlap(_ heard: [String], _ reference: [String]) -> Int {
            var longest = 0
            for start in reference.indices {
                var i = 0
                var j = start
                var matches = 0
                var end = 0
                var afterGap = false
                var streak = 0
                while i < heard.count && j < reference.count {
                    if heard[i] == reference[j] {
                        matches += 1
                        i += 1
                        j += 1
                        streak += 1
                        if !afterGap || streak >= 2 { end = i }
                    } else {
                        afterGap = true
                        streak = 0
                        guard i + 1 < heard.count, j + 1 < reference.count else { break }
                        if heard[i] == reference[j + 1] { j += 1 }
                        else if heard[i + 1] == reference[j] { i += 1 }
                        else if heard[i + 1] == reference[j + 1] { i += 1; j += 1 }
                        else { break }
                    }
                }
                if matches == end || (matches >= 3 && matches * 4 >= end * 3) {
                    longest = max(longest, end)
                }
            }
            return longest
        }

        let prefix = overlap(tokens, echo)
        if prefix == words.count { return "" }
        var first = prefix >= 2 ? prefix : 0
        // Overlapping voices can cause the recognizer to repeat the end of its
        // last phrase ("at eight, to eight"). Keep corrections to a new value.
        if prefix >= 3, first + 1 < tokens.count,
           ["to", "at", "the"].contains(tokens[first]),
           tokens[first + 1] == tokens[prefix - 1] {
            first += 2
        }
        if first == words.count { return "" }
        let remainder = Array(tokens[first...])
        let suffix = overlap(Array(remainder.reversed()), Array(echo.reversed()))
        let last = words.count - (suffix >= 3 ? suffix : 0)
        guard first < last else { return "" }
        return String(transcript[words[first].startIndex..<words[last - 1].endIndex])
    }

    mutating func inviteFollowUp(wakeOnly: Bool = false) {
        guard !wakeOnly else { return }
        awake = true
        needsPrefix = false
    }

    mutating func startManually(draft: String) {
        self = WakeUtterance()
        originalDraft = draft
        inviteFollowUp()
    }

    mutating func nextRecognition() {
        needsPrefix = !awake
    }
}

// Interim hypotheses are private to the turn. Only a change of listening
// state needs to invalidate the composer.
@MainActor @Observable private final class BufferedVoiceTurn {
    private(set) var awake = false
    @ObservationIgnored var hypothesis = WakeUtterance() {
        didSet { if awake != hypothesis.awake { awake = hypothesis.awake } }
    }
}

struct WakeDialogue: View {
    @Binding var enabled: Bool
    @Binding var muted: Bool
    @Binding var wakeOnly: Bool
    @Binding var acceptingMessage: Bool
    let parkVoice: () -> Void
    @Binding var draft: String
    let available: Bool
    let speaking: Bool
    let speech: ReplySpeech?
    let submit: (String) -> Void
    let report: (String) -> Void
    let microphone: DesktopDictation
    var cancelFromEditor: PassthroughSubject<Void, Never>? = nil
    @State private var conversationAwake = false
    @State private var voiceTurn = BufferedVoiceTurn()
    @State private var timeout: Task<Void, Never>?
    @State private var followingAddress = false
    @State private var ending = false
    @State private var cycle = 0
    @State private var error: String?
    @State private var listening = false
    @State private var pausedWords = ""
    @State private var segments: [String] = []
    @State private var interruption: InterruptionInput?
    private var message: String { (segments + [voiceTurn.hypothesis.words]).filter { !$0.isEmpty }.joined(separator: " ") }
    @State private var pendingWakeMessage: String?
    @State private var currentPhase: ScenePhase = .inactive
    @Environment(\.scenePhase) private var scenePhase

    static func canListen(enabled: Bool, available: Bool, standby: Bool, foreground: Bool, ownsDraft: Bool) -> Bool {
        enabled && available && (standby || (foreground && ownsDraft))
    }

    private struct ListeningSession: Equatable {
        let cycle: Int
        let playbackGeneration: UUID?
    }

    private var ready: Bool {
        Self.canListen(enabled: enabled && !muted && !speaking && speech?.activeID == nil, available: available, standby: wakeOnly,
                       foreground: scenePhase == .active, ownsDraft: true)
    }
    private var status: String {
        if let error { return error }
        if !enabled { return "Voice conversation" }
        if muted { return "Microphone muted" }
        if speech?.activeID != nil { return speech?.paused == true ? "Marin paused" : "Marin is speaking…" }
        if !ready { return speaking ? "Marin is speaking…" : "Voice conversation paused" }
        if wakeOnly { return "Waiting for Hey Trusty" }
        if voiceTurn.awake { return "Listening for your message…" }
        return listening ? "Say “Hey Trusty”" : "Starting microphone…"
    }

    var body: some View {
        HStack(spacing: 3) {
            if enabled && !muted {
                if speaking || speech?.activeID != nil {
                    Text(speech?.paused == true ? "Marin paused" : "Marin is speaking").font(.caption2)
                } else if available && !voiceTurn.awake && (listening || !draft.isEmpty) {
                    Button(action: listenNow) {
                        Text("Listen now").font(.caption.weight(.semibold))
                    }
                        .accessibilityLabel("Listen now")
                        .controlSize(.small)
                        .help("Start dictating without saying Hey Trusty")
                } else if listening {
                    Text(voiceTurn.awake ? "Listening" : "Say Hey Trusty").font(.caption2)
                } else {
                    Text(ready ? "Starting mic…" : "Mic paused").font(.caption2)
                        .help(status)
                }
            }
            if enabled {
                Toggle(isOn: $muted) {
                    Image(systemName: muted ? "play.circle" : "pause.circle")
                        .foregroundStyle(muted ? Foundry.accent : Foundry.secondary)
                        .frame(width: 32, height: 36).contentShape(Rectangle())
                }
                .toggleStyle(.button)
                .buttonStyle(.plain)
                .accessibilityLabel(muted ? "Resume listening" : "Pause listening")
                .accessibilityValue(muted ? "Muted" : "Unmuted")
                .help(muted ? "Muted · Click to resume listening" : "Pause listening")
            }
            Toggle(isOn: $enabled) {
                Image(systemName: enabled ? "waveform.circle.fill" : "waveform.circle")
                    .foregroundStyle(enabled ? Foundry.accent : Foundry.secondary).frame(width: 34, height: 36).contentShape(Rectangle())
            }
            .toggleStyle(.button)
            .buttonStyle(.plain)
            .accessibilityValue(status)
            .contextMenu {
                if enabled && !muted {
                    Button(wakeOnly ? "Resume conversation" : "Wait for Hey Trusty") {
                        changeStandby(!wakeOnly)
                    }
                }
            }
            .accessibilityLabel("Voice conversation")
            .help("\(status) · Say “Hey Trusty” or click Listen now to start. Keep speaking to take a turn, or press Stop.")
        }
        .onChange(of: ready && listening && voiceTurn.awake && speech?.activeID == nil && !speaking, initial: true) { _, value in
            acceptingMessage = value
        }
        .task(id: enabled && !muted && !wakeOnly && conversationAwake && available && scenePhase == .active ? speech?.activeID : nil) {
            guard enabled, !muted, !wakeOnly, conversationAwake, available, scenePhase == .active,
                  let speech, let id = speech.activeID, let monitor = InterruptionInput() else { return }
            var pausedAt: ContinuousClock.Instant?
            var lastOnset: ContinuousClock.Instant?
            defer { if speech.activeID == id { speech.setPaused(false) } }
            while !Task.isCancelled && speech.activeID == id {
                let now = ContinuousClock.now
                if let start = pausedAt {
                    // Device VAD has a release tail. Once playback is silent, require
                    // actual continued input rather than promoting that tail to a turn.
                    let lastSignal = max(start, monitor.lastSignal ?? start)
                    if lastSignal.duration(to: now) >= .milliseconds(350) {
                        speech.setPaused(false)
                        monitor.holdBeginning(false)
                        pausedAt = nil
                    } else if start.duration(to: lastSignal) >= .milliseconds(700),
                              lastSignal.duration(to: now) < .milliseconds(120) {
                        interruption = monitor
                        speech.abandonProgress(id)
                        return
                    }
                } else if let onset = monitor.activity.voiceBegan, onset != lastOnset,
                          onset.duration(to: now) >= .milliseconds(90),
                          let signal = monitor.lastSignal, signal.duration(to: now) < .milliseconds(150) {
                    lastOnset = onset
                    monitor.holdBeginning(true)
                    speech.setPaused(true)
                    pausedAt = now
                }
                do { try await Task.sleep(for: .milliseconds(25)) } catch { return }
            }
        }
        .onChange(of: muted) { _, paused in
            pendingWakeMessage = nil
            interruption = nil
            if paused {
                pausedWords = message
                reset()
            } else {
                reset()
                if !pausedWords.isEmpty { segments = [pausedWords] }
                pausedWords = ""
                cycle += 1
            }
        }
        .onChange(of: enabled) { _, on in
            if on { error = nil } else { conversationAwake = false; pausedWords = ""; interruption = nil; pendingWakeMessage = nil; reset() }
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            currentPhase = phase
            if phase != .active { interruption = nil }
            if phase == .active, enabled, !muted, let message = pendingWakeMessage {
                pendingWakeMessage = nil
                wakeOnly = false
                submit(message)
            }
        }
        .task(id: ready ? ListeningSession(cycle: cycle, playbackGeneration: speech?.generation) : nil) {
            guard ready else {
                if !muted { reset() }
                return
            }
            do {
                if interruption == nil, let deadline = speech?.resumeListeningAfter {
                    try await ContinuousClock().sleep(until: deadline)
                }
                try Task.checkCancellation()
                guard speech?.activeID == nil else { return }
                followingAddress = false
                speech?.dialogueMicrophone = microphone
                microphone.dialogueGraph = speech?.audioGraph
                let playbackGeneration = speech?.generation
                var playbackPrefix = interruption == nil ? "" : (speech?.echoReference() ?? "")
                microphone.waitingForWakeWord = !conversationAwake
                microphone.stagedInterruption = interruption
                interruption = nil
                try await microphone.listenForDialogue { text, address, final, problem in
                    guard speech?.generation == playbackGeneration else { return }
                    guard enabled, !muted, speech?.activeID == nil, (wakeOnly || currentPhase == .active) else { reset(); return }
                    if let problem { fail(problem); return }
                    if let text {
                        if (wakeOnly || !voiceTurn.awake), address != nil { followingAddress = true }
                        let transcript = followingAddress ? (address ?? text) : text
                        let wasAwake = voiceTurn.awake
                        let heard: String
                        if wasAwake && followingAddress {
                            var addressed = WakeUtterance()
                            addressed.transcribe(transcript, final: final)
                            heard = addressed.awake ? addressed.words : transcript
                        } else {
                            heard = transcript
                        }
                        // A terminal callback can contain just the address or no text.
                        // Preserve the last actual message until this segment is committed.
                        let revision = WakeUtterance.excludingEcho(heard, playback: playbackPrefix)
                        if !final || !revision.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !wasAwake {
                            voiceTurn.hypothesis.transcribe(revision, final: final)
                        }
                        if voiceTurn.awake { voiceTurn.hypothesis.inviteFollowUp() }
                        if voiceTurn.awake { conversationAwake = true }
                        if wakeOnly && !wasAwake && voiceTurn.awake && !NSApp.isActive {
                            let window = NSApp.mainWindow ?? NSApp.windows.first(where: { $0.canBecomeMain })
                            NSApp.unhide(nil)
                            window?.deminiaturize(nil)
                            window?.makeKeyAndOrderFront(nil)
                            NSApp.activate()
                        }
                        if !wasAwake && voiceTurn.awake && currentPhase == .active {
                            wakeOnly = false
                        }
                    }
                    if final {
                        if !voiceTurn.hypothesis.words.isEmpty { segments.append(voiceTurn.hypothesis.words) }
                        voiceTurn.hypothesis = WakeUtterance()
                        if conversationAwake { voiceTurn.hypothesis.inviteFollowUp() }
                        followingAddress = false
                        playbackPrefix = ""
                        if ending { finish(); return }
                    }
                    if ending { return }
                    armTimeout()
                }
                listening = true
                armTimeout()
            } catch is CancellationError {} catch {
                if !Task.isCancelled { fail(error.localizedDescription) }
            }
        }
        .onReceive(cancelFromEditor?.eraseToAnyPublisher() ?? Empty<Void, Never>().eraseToAnyPublisher()) {
            cancelListening()
        }
        .onDisappear { interruption = nil; acceptingMessage = false; reset() }
    }

    private func cancelListening() {
        guard enabled, !muted, !speaking, speech?.activeID == nil else { return }
        segments = []
        voiceTurn.hypothesis = WakeUtterance()
        muted = true
        pendingWakeMessage = nil
        reset()
    }

    private func listenNow() {
        guard enabled, !muted, available, !speaking, speech?.activeID == nil else { return }
        reset()
        conversationAwake = true
        voiceTurn.hypothesis.startManually(draft: "")
        pendingWakeMessage = nil
        wakeOnly = false
        cycle += 1
    }

    private func changeStandby(_ parked: Bool) {
        interruption = nil
        pendingWakeMessage = nil
        if !parked { listenNow(); return }
        conversationAwake = false
        parkVoice()
        reset()
        wakeOnly = parked
        cycle += 1
    }

    private func armTimeout() {
        timeout?.cancel()
        guard !message.isEmpty else { return }
        timeout = Task {
            do { try await Task.sleep(for: DesktopDictation.endOfTurn) } catch { return }
            while let lastVoice = microphone.recentVoice {
                let remaining = ContinuousClock.now.duration(to: lastVoice + DesktopDictation.endOfTurn)
                if remaining <= .zero { break }
                do { try await Task.sleep(for: remaining) } catch { return }
            }
            ending = true
            microphone.finishDialogueAudio()
            do { try await Task.sleep(for: .milliseconds(450)) } catch { return }
            finish()
        }
    }

    private func finish() {
        let message = self.message
        if enabled, !muted, speech?.activeID == nil, (currentPhase == .active || (wakeOnly && voiceTurn.awake)), !message.isEmpty {
            if currentPhase == .active { wakeOnly = false; submit(message) }
            else { pendingWakeMessage = message }
        }
        reset()
        cycle += 1
    }

    private func fail(_ message: String) {
        reset()
        report(message)
        error = message
        enabled = false
    }

    private func reset() {
        timeout?.cancel()
        segments.removeAll()
        microphone.cancel()
        ending = false
        listening = false
        voiceTurn.hypothesis = WakeUtterance()
        if enabled && conversationAwake && !wakeOnly { voiceTurn.hypothesis.inviteFollowUp() }
    }
}
