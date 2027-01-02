import CryptoKit
import SwiftUI

/// Runs the owner's Apple shortcuts and takes their results back (#14459).
///
/// Why: Apple runs a shortcut from another app only by a jump into Shortcuts. Any app can open the way back, and iOS may
/// end this app meanwhile.
/// What: one run at a time. `start` claims the request on the Mac, notes the run on the device and then jumps. The way back
/// carries a random code that counts once; only its hash is kept. With no answer the owner may send the result as unknown, never as done. The
/// file holds the owner's list, the last runs (time, name, result) and the open run, never the text or the output. It is
/// readable only while the device is unlocked and is in no backup. An unsent message of the conversation waits sealed in a
/// file of its own, from just before the jump until the return.
/// Test: `PhoneShortcutTests`, `PhoneShortcutDraftTests`.
@MainActor @Observable final class ShortcutRunner {
    struct Entry: Codable, Equatable, Identifiable { let id: UUID; let at: Date; let name: String; var result: OwnerShortcut.Result }
    struct Run: Codable, Equatable {
        let id: UUID
        let key: ThreadKey
        let turn: String
        let request: String
        let name: String
        let token: String
        /// The hash of the code in the way back; nil once Shortcuts answered.
        var code: Data?
        var result: OwnerShortcut.Result?
    }
    private struct Saved: Codable {
        /// 64 random digits, made once. Only `claim` sends it; nothing shows or logs it.
        var device = ShortcutRunner.random()
        var names: [String] = []
        var entries: [Entry] = []
        var run: Run?
        /// The turn whose claim was asked for and whose answer did not come, so the claim can be this device's own.
        var asked: String?
        /// Turns whose shortcut may have opened here and whose result the Mac did not confirm. None of them runs again.
        var started: [String] = []
    }

    static let maxNames = 50, maxEntries = 20, maxStarted = 500
    /// Encoded bytes; Apple names no limit for a link.
    static let maxURL = 32_000
    static let missing = "Shortcuts could not be opened. Install Apple’s Shortcuts app, then try again. Nothing was run."
    static let notSaved = "This device could not note the run, so nothing was run."
    static let tooLong = "The text is too long for the way into Shortcuts. Nothing was run. Ask the assistant for a shorter text."
    static let changed = "This offer changed or was already answered or dismissed, perhaps on another device. Nothing was run."
    static let before = "Shortcuts was already opened for this offer on this device, so it does not run again."
    static let elsewhere = "This shortcut is running on another device. Nothing was run here."
    static let update = "The Mac must be updated for shortcuts. Update Trusty Assistants on the Mac, then try again."
    static let lost = "iOS closed the app before the result was sent. The output is gone; only the result is left."

    static let unkept = "Your unsent message could not be saved on this device, so nothing was run. "
        + "If iOS closes the app during the run, the message is lost. Send it first, or run anyway."
    static let unreadable = "Your unsent message could not be read after the shortcut and was removed."
    static let notBack = "Your unsent message is not back yet, because this device could not read it. It is still saved, and the app tries again."
    static let copyStays = "The saved copy of your unsent message could not be deleted. The app tries again later."

    private var saved: Saved
    private(set) var starting = false
    private(set) var sending = false
    /// Why the result was not sent.
    private(set) var problem: String?
    /// The app is back for a while and Shortcuts has not answered. That says nothing about the shortcut, so nothing is sent.
    private(set) var overdue = false
    /// The output, only in memory; nil after iOS ended the app.
    private(set) var output: String?
    /// What went wrong with the unsent message after the return.
    var draftNote: String?
    /// Where this process left the copy. The text itself is then still in memory, so the copy is only deleted.
    @ObservationIgnored private var copy: URL?
    /// No copy from before this start of the app waits. Until then nothing overwrites or deletes that file.
    @ObservationIgnored private var looked = false
    /// `notBack` was said since the app came back.
    @ObservationIgnored private var told = false
    /// The app was in the background since the jump, so a missing answer can be judged.
    @ObservationIgnored private var left: Bool
    /// The file was read, or there is none.
    @ObservationIgnored private var known = false
    @ObservationIgnored private let file: URL
    @ObservationIgnored private let grace: Duration
    @ObservationIgnored private let open: @MainActor (URL) async -> Bool

    var run: Run? { saved.run }
    var names: [String] { saved.names }
    var entries: [Entry] { saved.entries }

    init(file: URL = .applicationSupportDirectory.appending(path: "shortcuts.json"), grace: Duration = .seconds(10),
         open: @escaping @MainActor (URL) async -> Bool = { await UIApplication.shared.open($0) }) {
        self.file = file
        self.grace = grace
        self.open = open
        saved = Saved()
        left = false
        read()
    }

    /// Reads the file once. A locked device refuses it; the app then asks again when it is active, and until then writes nothing.
    func read() {
        guard !known else { return }
        do {
            let data = try Data(contentsOf: file)
            saved = (try? JSONDecoder().decode(Saved.self, from: data)) ?? Saved()
        } catch CocoaError.fileReadNoSuchFile {} catch { return }
        known = true
        left = saved.run != nil
        if saved.run?.result == .unknown { output = "" } // There was none to lose.
    }

    private func save() throws {
        guard known else { throw ChatError("The list of shortcuts cannot be read yet. Unlock the device and try again.") }
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(saved).write(to: file, options: [.atomic, .completeFileProtection])
        var place = file, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try place.setResourceValues(values)
    }

    private nonisolated static func random() -> String {
        SymmetricKey(size: .bits256).withUnsafeBytes { $0.map { String(format: "%02x", $0) }.joined() }
    }

    // MARK: The owner's list

    /// The name as the owner wrote it; accents count the same in either spelling.
    func listed(_ name: String) -> String? {
        let wanted = Array(name.precomposedStringWithCanonicalMapping.utf8)
        return saved.names.first { Array($0.precomposedStringWithCanonicalMapping.utf8) == wanted }
    }

    /// The reason when the name is not added.
    func add(_ typed: String) -> String? {
        let name = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return "Type the name of a shortcut." }
        guard OwnerShortcut.count(name) <= 200, !name.contains(where: \.isNewline), !name.contains("\t"), OwnerShortcut.shown(name) == name else {
            return "A name is one line of at most 200 characters, with no hidden ones."
        }
        guard listed(name) == nil else { return "This name is already in the list." }
        guard saved.names.count < Self.maxNames else { return "The list is full: at most \(Self.maxNames) shortcuts." }
        saved.names.append(name)
        return kept { $0.names.removeLast() }
    }

    func remove(_ name: String) -> String? {
        let before = saved.names
        saved.names.removeAll { $0 == name }
        return kept { $0.names = before }
    }

    func deleteEntries() -> String? {
        let before = saved.entries
        saved.entries = []
        return kept { $0.entries = before }
    }

    private func kept(_ undo: (inout Saved) -> Void) -> String? {
        do { try save(); return nil }
        catch { undo(&saved); return "This device could not save the change. " + error.localizedDescription }
    }

    // MARK: The jump

    /// Whether the card offers Run. A claimed request is offered only when the claim can be this device's own.
    func offers(_ request: OwnerRequest, turn: String) -> Bool {
        request.shortcut != nil && request.status == .open && !hasStarted(turn) && (request.claimed != true || saved.asked == turn)
    }

    /// The Mac gives the same device its claim again, also after the jump. So the app itself keeps a second run away.
    func hasStarted(_ turn: String) -> Bool { saved.started.contains(turn) }

    /// The reason when nothing was run. Every call comes from a tap on the card that shows `request`.
    /// `unkept`: the owner was told that the unsent message cannot be saved, and runs all the same.
    func start(_ request: OwnerRequest, of turn: String, in key: ThreadKey, store: ChatStore, unkept: Bool = false) async -> String? {
        guard !starting else { return nil }
        if let run = saved.run { return "“\(run.name)” has not finished. See its card, or Settings, Shortcuts." }
        if hasStarted(turn) { return Self.before }
        guard let offer = request.shortcut, offers(request, turn: turn), !store.settling.contains(turn) else { return nil }
        guard let name = listed(offer.name) else { return "“\(OwnerShortcut.shown(offer.name))” is not in this device’s list." }
        let code = Self.random()
        guard let url = Self.link(name: name, text: offer.text, code: code) else { return Self.tooLong }
        starting = true
        defer { starting = false }
        // #14218: at the tap, so that a conversation sends nothing during the claim. `keep` judges the answer.
        _ = await store.endListening?()
        let asked = saved.asked
        saved.asked = turn
        guard kept({ $0.asked = asked }) == nil else { return Self.notSaved }
        let claim: ChatAPI.Claim
        do { claim = try await store.api.claim(key, turn: turn, request: request.id, device: saved.device) }
        catch { return await refused(error.localizedDescription, turn, key, store) }
        guard !store.closed, let now = claim.request.value, now.id == request.id, now.question == request.question, now.shortcut == offer else {
            return await giveBack(claim.token, request, turn, key, store, because: Self.changed)
        }
        // After the claim, so that words typed during it are in the copy.
        let safe = await keep(key, in: store)
        guard safe || unkept, !store.closed else {
            dropCopy()
            return await giveBack(claim.token, request, turn, key, store, because: safe ? Self.changed : Self.unkept)
        }
        let run = Run(id: UUID(), key: key, turn: turn, request: request.id, name: name, token: claim.token,
                      code: Data(SHA256.hash(data: Data(code.utf8))))
        let before = saved
        saved.asked = nil
        saved.run = run
        // Before the jump: whatever happens from here on, a new start of the app knows of it.
        saved.started = Array((saved.started + [turn]).suffix(Self.maxStarted))
        saved.entries.insert(Entry(id: run.id, at: .now, name: name, result: .unknown), at: 0)
        saved.entries = Array(saved.entries.prefix(Self.maxEntries))
        guard kept({ $0 = before }) == nil else {
            dropCopy()
            return await giveBack(claim.token, request, turn, key, store, because: Self.notSaved)
        }
        left = false
        problem = nil
        output = nil
        store.setRequest(now, of: turn, in: key)
        guard await open(url) else {
            guard saved.run == run else { return nil } // An answer came all the same.
            dropCopy()
            saved.run = nil
            saved.entries.removeAll { $0.id == run.id }
            saved.started.removeAll { $0 == turn }
            saved.asked = turn
            try? save()
            return await giveBack(claim.token, request, turn, key, store, because: Self.missing)
        }
        return nil
    }

    /// The owner's tap for a run that this device let go: the claim comes again, and only the result "unknown" goes out.
    func giveUp(_ request: OwnerRequest, of turn: String, in key: ThreadKey, store: ChatStore) async -> String? {
        guard !starting, hasStarted(turn), let offer = request.shortcut else { return nil }
        if let run = saved.run { return "“\(run.name)” has not finished. See its card, or Settings, Shortcuts." }
        starting = true
        defer { starting = false }
        let claim: ChatAPI.Claim
        do { claim = try await store.api.claim(key, turn: turn, request: request.id, device: saved.device) }
        catch { return await refused(error.localizedDescription, turn, key, store) }
        guard !store.closed else { return nil }
        problem = nil
        output = ""
        saved.run = Run(id: UUID(), key: key, turn: turn, request: request.id, name: offer.name, token: claim.token, code: nil, result: .unknown)
        try? save()
        return nil
    }

    private func refused(_ reason: String, _ turn: String, _ key: ThreadKey, _ store: ChatStore) async -> String {
        let definite = [("request is running on another device", Self.elsewhere), (", not open", Self.changed), ("not found", Self.update),
                        ("TA refused the request.", Self.update)].first { reason.hasSuffix($0.0) }
        if definite != nil {
            saved.asked = nil
            try? save()
        }
        await store.syncRequests(key)
        return definite?.1 ?? "The Mac did not confirm the run, so nothing was run. " + reason
    }

    /// Shortcuts never opened. A claim that cannot be given back stays this device's own, so Run is offered again.
    private func giveBack(_ token: String, _ request: OwnerRequest, _ turn: String, _ key: ThreadKey, _ store: ChatStore,
                          because reason: String) async -> String {
        if let open = try? await store.api.release(key, turn: turn, request: request.id, token: token) {
            saved.asked = nil
            try? save()
            store.setRequest(open, of: turn, in: key)
        } else { await store.syncRequests(key) }
        return reason
    }

    /// Only letters, digits and `-._~` stand as they are, so no text can end its own parameter or change the way back.
    static func encoded(_ text: String) -> String {
        text.utf8.reduce(into: "") { out, byte in
            switch byte {
            case 0x30...0x39, 0x41...0x5A, 0x61...0x7A, 0x2D, 0x2E, 0x5F, 0x7E: out.unicodeScalars.append(Unicode.Scalar(byte))
            default: out += String(format: "%%%02X", byte)
            }
        }
    }

    /// nil when the link would be too long.
    static func link(name: String, text: String, code: String) -> URL? {
        // The code stands in the path, because Shortcuts adds its own `result` as a query.
        let back: (String) -> String = { "trustypair://shortcut/" + $0 + "/" + code }
        let parts = [("name", name), ("input", "text"), ("text", text), ("x-success", back("success")), ("x-cancel", back("cancel")),
                     ("x-error", back("error"))]
        let link = "shortcuts://x-callback-url/run-shortcut?" + parts.map { $0.0 + "=" + encoded($0.1) }.joined(separator: "&")
        return link.utf8.count <= maxURL ? URL(string: link) : nil
    }

    // MARK: The unsent message

    /// Whether the unsent text of `key` is on the device, or there is none. Files are not kept.
    /// The copy goes as soon as the text is sent or changed, so it is never older than the text in memory.
    private func keep(_ key: ThreadKey, in store: ChatStore) async -> Bool {
        store.draftBox.kept = nil
        let free = await restore(in: store)
        while !store.closed {
            // #14218: words spoken after this copy would delete it. The owner may have started to dictate during the claim.
            guard await store.endListening?() ?? true else {
                dropCopy()
                return false
            }
            let text = store.drafts[key, default: ""]
            guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, store.draftBox.sending[key] != text else {
                dropCopy()
                return true
            }
            guard free, let cache = store.cache else { return false }
            copy = cache.unsentFile
            do { try await cache.keepUnsent(.init(key: key, text: text)) }
            catch { dropCopy(); return false }
            guard store.drafts[key, default: ""] == text, store.draftBox.sending[key] != text else { continue } // Typed on or sent during the write.
            store.draftBox.kept = (key, text, { [weak self] in self?.dropCopy() })
            return true
        }
        return true
    }

    private func dropCopy() {
        guard let place = copy else { return }
        do {
            try ConversationCache.removeUnsent(at: place)
            copy = nil
        } catch { draftNote = Self.copyStays }
    }

    /// The app is back, with or without a result: the text goes into its own conversation, before a text
    /// that was typed there in the meantime, and the copy goes.
    /// Beside an app that never left the screen, the copy waits for the end of the run.
    func putBack(in store: ChatStore?) async {
        guard !starting, left || saved.run == nil || saved.run?.result != nil else { return }
        if copy != nil { return dropCopy() }
        if let store { _ = await restore(in: store) }
    }

    /// Whether no copy from before this start of the app waits any more. One that cannot be read for now stays, for the next try.
    private func restore(in store: ChatStore) async -> Bool {
        guard !looked else { return true }
        guard !store.closed, let cache = store.cache else { return false }
        do {
            let unsent = try await cache.readUnsent()
            guard !looked else { return true } // Another look was faster.
            guard !store.closed else { return false }
            if let unsent {
                let typed = store.drafts[unsent.key, default: ""]
                store.drafts[unsent.key] = typed.isEmpty || typed == unsent.text ? unsent.text : unsent.text + "\n\n" + typed
                // #14811: the copy keeps no mark and may hold dictated words, so a restored box goes spoken.
                store.draftBox.noteDictated(unsent.key)
            }
        } catch {
            guard !looked else { return true }
            guard !store.closed else { return false }
            guard error is ConversationCache.BadUnsent else {
                if !told { draftNote = Self.notBack }
                told = true
                return false
            }
            draftNote = Self.unreadable
        }
        looked = true
        copy = cache.unsentFile
        dropCopy()
        return true
    }

    // MARK: The way back

    /// Whether `url` is a way back from Shortcuts at all. A forged, old or repeated one is, and changes nothing.
    @discardableResult
    func receive(_ url: URL) -> Bool {
        guard url.scheme?.lowercased() == "trustypair", url.host()?.lowercased() == "shortcut" else { return false }
        let path = url.path(percentEncoded: true).split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        let results: [String: OwnerShortcut.Result] = ["success": .success, "cancel": .cancelled, "error": .failed]
        guard path.count == 3, path[0].isEmpty, let result = results[path[1]], let code = saved.run?.code,
              SHA256.hash(data: Data(path[2].utf8)) == code else { return true }
        let wanted = result == .success ? "result" : "errorMessage"
        settle(result, URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == wanted }?.value ?? "")
        return true
    }

    private func settle(_ result: OwnerShortcut.Result, _ text: String) {
        // An answer counts also after the owner chose "unknown", until that is on its way to the Mac.
        guard let run = saved.run, run.result == nil || (run.result == .unknown && result != .unknown && !sending) else { return }
        if result != .unknown { saved.run?.code = nil }
        overdue = false
        problem = nil
        saved.run?.result = result
        if let i = saved.entries.firstIndex(where: { $0.id == run.id }) { saved.entries[i].result = result }
        output = text
        try? save()
    }

    func enteredBackground() {
        left = true
        overdue = false
        told = false
    }

    /// The app is back and unlocked: an answer that is on its way gets a short time. After that the card only asks.
    func awaitAnswer() async {
        guard left, let run = saved.run, run.result == nil else { return }
        do { try await Task.sleep(for: grace) } catch { return }
        if saved.run?.id == run.id, saved.run?.result == nil { overdue = true }
    }

    func keepWaiting() { overdue = false }

    /// The owner's tap: no answer comes. The only way to "unknown".
    func sendUnknown() { settle(.unknown, "") }

    /// Lets the open run go. A result that would be lost needs the owner's word first; false asks for it.
    func stopRun(confirmed: Bool = false) -> Bool {
        guard confirmed || saved.run?.result == nil else { return false }
        forget()
        return true
    }

    // MARK: The result to the assistant

    var tooLarge: Bool { output.map { !OwnerShortcut.fits($0) } ?? false }

    /// What a new delivery depends on; the workspace calls `deliver` whenever it changes.
    struct Moment: Equatable { let run: Run?; let status: OwnerRequest.Status?; let busy, loaded, sending: Bool }
    func moment(in store: ChatStore) -> Moment {
        guard let run = saved.run else { return Moment(run: nil, status: nil, busy: false, loaded: false, sending: false) }
        return Moment(run: run, status: store.request(run.turn, in: run.key)?.status, busy: store.busy.contains(run.key), loaded: store.loaded,
                      sending: sending)
    }

    /// Sends a known result by itself, once. After a problem, after a loss, or when it is too large, only a tap sends it.
    func deliver(in store: ChatStore) async {
        guard let run = saved.run, run.result != nil, problem == nil else { return }
        // An answered request needs no output: the Mac has it.
        guard store.request(run.turn, in: run.key)?.status == .answered || (output != nil && !tooLarge) else { return }
        if store.messages[run.key] == nil {
            if store.loaded, store.selection != run.key { store.selection = run.key }
            return
        }
        await send(output ?? "", in: store)
    }

    /// The owner's tap: the output again, its first part, or only the result after a loss.
    func sendNow(in store: ChatStore) async {
        await send(output.map { OwnerShortcut.fits($0) ? $0 : OwnerShortcut.firstPart(of: $0) } ?? "", in: store)
    }

    private func send(_ text: String, in store: ChatStore) async {
        guard !sending, let run = saved.run, let result = run.result, let request = store.request(run.turn, in: run.key),
              !store.busy.contains(run.key) else { return }
        sending = true
        defer { sending = false }
        problem = nil
        var note: String?
        if request.status == .open {
            note = await store.answerShortcut(run.turn, in: run.key, result: result, output: text, token: run.token)
        }
        guard saved.run?.id == run.id, !store.closed else { return } // The next session goes on.
        switch store.request(run.turn, in: run.key)?.status {
        case .answered: // The Mac has the result, also when only its receipt was lost.
            _ = await store.readResult(run.turn, in: run.key)
            if !store.closed {
                saved.started.removeAll { $0 == run.turn }
                forget()
            }
        case .dismissed: problem = "The request was dismissed, so the result was not sent."
        case .open, nil:
            problem = note.map { $0.contains("unknown field") || $0.hasSuffix("TA refused the request.") ? Self.update : $0 }
                ?? "Not sent. Try again."
        }
    }

    /// Lets the open run go; its entry stays.
    func forget() {
        saved.run = nil
        saved.asked = nil
        output = nil
        problem = nil
        overdue = false
        try? save()
    }
}
