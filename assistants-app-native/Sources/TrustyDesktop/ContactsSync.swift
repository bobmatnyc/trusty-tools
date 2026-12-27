#if os(macOS)
import Foundation

struct ContactsReport: Decodable, Equatable, Sendable {
    let version: Int
    let assistant: String
    let contacts, new, changed, unchanged, named, values_left, gone: Int
    let left: [String: Int]
    let accept, run, last_run: String?

    var writes: Bool { new + changed + named > 0 }

    /// What the owner decides by, in the order of the sheet.
    var rows: [(String, Int)] {
        var all = [("Contacts read", contacts), ("New entries", new), ("Entries that change", changed),
                   ("Entries that get a name", named), ("Unchanged", unchanged)]
        if gone > 0 { all.append(("Not in this account any more; nothing is deleted", gone)) }
        if values_left > 0 { all.append(("Addresses and numbers left out: not valid", values_left)) }
        for (why, count) in left.sorted(by: { $0.key < $1.key }) { all.append(("Left out: " + why, count)) }
        return all
    }
}

/// Who takes the contacts and what can be undone, before any contact is read.
struct ContactsState: Decodable, Equatable, Sendable {
    let assistant: String
    let last_run: String?
}

struct ContactsUndone: Decodable, Equatable, Sendable {
    let version: Int
    let assistant: String
    let removed, restored, already, left: Int

    var rows: [(String, Int)] {
        var all = [("Entries removed", removed), ("Entries put back", restored)]
        if already > 0 { all.append(("Already undone", already)) }
        if left > 0 { all.append(("Changed since, so left alone", left)) }
        return all
    }
}

struct ContactsBody: Encodable, Sendable {
    static let most = 8 * 1024 * 1024
    var contacts: [SyncContact]?
    var accept: String?
    var run: String?
}

/// The word that the console gives with a refusal.
struct ContactsKind: Decodable { let kind: String? }

/// A refusal in plain words. It never holds anything of a contact.
struct ContactsRefusal: LocalizedError, Equatable {
    let errorDescription: String?
    init(_ text: String) { errorDescription = text }

    init(status: Int, kind: String?) {
        errorDescription = switch (status, kind) {
        case (_, "not_set"?): "No assistant on this Mac is set up to take Apple contacts."
        case (_, "taken"?): "More than one assistant is set up to take Apple contacts. Only one may be."
        case (_, "changed"?): "The contacts or the assistant’s entries changed since the preview. Nothing was written. Start again."
        case (_, "not_allowed"?): "The CTO Assistant takes no Apple contacts."
        case (_, "not_found"?): "That sync is not there any more."
        case (_, "busy"?): "Another sync runs. Try again shortly."
        case (_, "ta_missing"?): "The command that writes contacts is missing on this Mac."
        case (_, "timeout"?): "The Mac took too long. Start again; it goes on from there."
        case (_, "too_large"?), (413, _): "There are too many contacts to send."
        case (403, _): "Contacts can be synced only in the app on this Mac."
        case (404, _): "Trusty Assistants on this Mac must be updated for contacts."
        default: "Contacts could not be synced (\(status))."
        }
    }
}

extension ChatAPI {
    /// #14462: this Mac only. The verifier and the console both refuse it from a phone or another computer.
    func contacts<T: Decodable & Sendable>(_ verb: String, _ body: ContactsBody?, wait: TimeInterval = 250) async throws -> T {
        let data = try body.map { try JSONEncoder().encode($0) } ?? Data()
        guard data.count <= ContactsBody.most else { throw ContactsRefusal(status: 413, kind: nil) }
        let url = ["console", "assistants", "settings", "contacts", verb].reduce(session.base) { $0.appendingPathComponent($1) }
        // The console waits up to 240 seconds.
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: wait)
        request.httpMethod = "POST"
        request.httpBody = data
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(try await consoleOrigin(), forHTTPHeaderField: "Origin")
        let (answer, response) = try await session.transport.data(for: session.signed(request))
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else {
            throw ContactsRefusal(status: status, kind: try? JSONDecoder().decode(ContactsKind.self, from: answer).kind)
        }
        return try JSONDecoder().decode(T.self, from: answer)
    }

    func contactsState() async throws -> ContactsState { try await contacts("state", nil, wait: 20) }
}

/// Reads the owner's contacts at a tap, shows what a sync would do, and writes only at a second tap (#14462).
///
/// Why: the contacts are private; the owner sees numbers first and can take a sync back.
/// What: one step at a time. The list is only in memory, from the read until the write, a problem, an undo or `close`.
/// Test: `ContactsSyncTests`.
@MainActor @Observable final class ContactsSync {
    enum Step: Equatable { case start, refused, reading(String), writing(String), preview(ContactsReport), written(ContactsReport), undone(ContactsUndone) }

    private(set) var step = Step.start
    private(set) var account: ContactAccount?
    /// The other accounts by name, so that the owner sees what is not read.
    private(set) var unread: [String] = []
    /// macOS shares only some contacts.
    private(set) var limited = false
    private(set) var lastRun: String?
    private(set) var assistant: String?
    /// The console takes one request at a time, so the buttons wait for `open`.
    private(set) var opening = false
    private(set) var problem: String?
    private var contacts: [SyncContact] = []
    @ObservationIgnored private var closed = false
    @ObservationIgnored private let api: ChatAPI
    @ObservationIgnored private let book: any AddressBook

    init(api: ChatAPI, book: any AddressBook) {
        self.api = api
        self.book = book
    }

    var held: Int { contacts.count }
    var writing: Bool { if case .writing = step { true } else { false } }
    private var working: Bool { if case .reading = step { true } else { writing || opening } }

    /// The sheet is open. It names the assistant, and the account when macOS already allows that. It reads no
    /// contact. A setting that is missing on this Mac is said here, before macOS is asked for anything.
    func open() async {
        guard step == .start, !closed else { return }
        opening = true
        defer { opening = false }
        switch book.access() {
        case .unasked: break
        case .refused: step = .refused; return
        case .some, .all: try? await findAccount()
        }
        do {
            let state = try await api.contactsState()
            guard !closed else { return }
            assistant = state.assistant
            lastRun = state.last_run
        } catch { problem = Self.words(error, "Nothing was read.") }
    }

    /// The sheet is gone.
    func close() {
        closed = true
        contacts = []
    }

    private func findAccount() async throws {
        let all = try await Task.detached { [book] in try book.accounts() }.value
        account = ContactAccount.chosen(all)
        unread = all.filter { $0 != account }.map(\.label).sorted()
        limited = book.access() == .some
    }

    /// The first tap: macOS asks when it never did, then the list is read and only previewed.
    func read() async {
        guard !working, !closed else { return }
        problem = nil
        contacts = []
        step = .reading("Waiting for your answer to macOS…")
        if book.access() == .unasked { await book.ask() }
        guard !closed else { return }
        switch book.access() {
        case .refused: step = .refused; return
        case .unasked: step = .start; return
        case .some, .all: step = .reading("Reading your contacts…")
        }
        let list: [SyncContact]
        do {
            try await findAccount()
            guard let account else { return stop("This Mac has no single iCloud account or On My Mac list in Contacts, so nothing was read.") }
            list = try await Task.detached { [book] in try book.contacts(in: account) }.value
        } catch { return stop("macOS could not read your contacts.") }
        guard !closed else { return }
        guard !list.isEmpty else { return stop("This account has no contacts, so there is nothing to sync.") }
        guard list.count <= SyncContact.most, Set(list.map(\.id)).count == list.count else {
            return stop("There are more than \(SyncContact.most.formatted()) contacts, or one stands twice. Nothing was sent.")
        }
        contacts = list
        do {
            let report: ContactsReport = try await api.contacts("preview", ContactsBody(contacts: contacts))
            guard !closed else { return }
            guard report.version == 1, report.run == nil else { throw ContactsRefusal(status: 404, kind: nil) }
            lastRun = report.last_run
            step = .preview(report)
        } catch { stop(Self.words(error, "Nothing was written.")) }
    }

    /// The second tap: exactly the list of the preview.
    func write() async {
        guard case .preview(let report) = step, let accept = report.accept, report.writes, !closed else { return }
        problem = nil
        step = .writing("Writing…")
        do {
            let written: ContactsReport = try await api.contacts("apply", ContactsBody(contacts: contacts, accept: accept))
            contacts = []
            lastRun = written.run ?? lastRun
            step = .written(written)
        } catch { stop(Self.words(error, "Some entries may be written. Read again to see what is left, or to undo.")) }
    }

    /// The owner's answer to the question before an undo.
    func undo() async {
        guard let run = lastRun, !working, !closed else { return }
        problem = nil
        contacts = []
        step = .writing("Undoing…")
        do {
            let undone: ContactsUndone = try await api.contacts("undo", ContactsBody(run: run))
            lastRun = nil
            step = .undone(undone)
        } catch { stop(Self.words(error, "Some entries may be undone. Read again to see where it stands.")) }
    }

    private func stop(_ text: String) {
        contacts = []
        problem = text
        step = .start
    }

    /// Any other error is a lost connection or an answer that cannot be read.
    private static func words(_ error: any Error, _ unsure: String) -> String {
        (error as? ContactsRefusal)?.errorDescription ?? "The Mac’s service did not answer. " + unsure
    }
}
#endif
