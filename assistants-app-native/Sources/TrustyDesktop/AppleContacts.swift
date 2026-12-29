#if os(macOS)
@preconcurrency import Contacts
import Foundation

/// One contact as the console takes it (#14462).
///
/// Why: a field that is not here can neither be sent nor be asked for.
/// What: the contract's fields and limits. A name, company or title is cut; an address or number that is too long is left
/// out, because a cut one is another one. Printing or mirroring a contact, as a log or a crash text does, shows none of it.
/// Test: `ContactsSyncTests`.
struct SyncContact: Encodable, Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    static let most = 20_000
    let id: String
    let name: String?
    let addresses: [String]
    let phones: [String]
    let organization: String?
    let title: String?

    /// nil when the id is none that the console takes.
    init?(id: String, name: String, addresses: [String], phones: [String], organization: String, title: String) {
        guard (1...200).contains(id.utf8.count), id.utf8.allSatisfy({ (0x21...0x7E).contains($0) }) else { return nil }
        self.id = id
        self.name = Self.cut(name)
        self.addresses = Self.values(addresses)
        self.phones = Self.values(phones)
        self.organization = Self.cut(organization)
        self.title = Self.cut(title)
    }

    private static func cut(_ text: String) -> String? {
        let plain = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return plain.isEmpty ? nil : String(String.UnicodeScalarView(plain.unicodeScalars.prefix(200)))
    }

    private static func values(_ all: [String]) -> [String] {
        Array(all.filter { !$0.isEmpty && $0.unicodeScalars.count <= 320 }.prefix(50))
    }

    var description: String { "a contact" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: [:]) }
}

/// An account in Contacts, such as iCloud. It holds no person.
struct ContactAccount: Equatable, Sendable {
    enum Kind: Sendable { case local, cardDAV, other }
    let id: String
    let name: String
    let kind: Kind

    var label: String { kind == .local ? "On My Mac" : name.isEmpty ? "An account without a name" : name }

    /// The rule beside the button, before an account is known.
    static let rule = "iCloud, or On My Mac if this Mac has no iCloud contacts"

    /// The ONE account that is read. Another choice is a change here and in `rule`.
    ///
    /// Why: a work account in Contacts would hand its people to a private assistant.
    /// What: iCloud by its name, because Google is a CardDAV account too. nil when none, or more than one, fits.
    static func chosen(_ all: [ContactAccount]) -> ContactAccount? {
        let cloud = all.filter { $0.kind == .cardDAV && $0.name.caseInsensitiveCompare("iCloud") == .orderedSame }
        let fits = cloud.isEmpty ? all.filter { $0.kind == .local } : cloud
        return fits.count == 1 ? fits[0] : nil
    }
}

enum ContactsAccess: Sendable { case unasked, refused, some, all }

/// Where the contacts come from. Tests use a made-up one; the real one is only made by the settings page.
protocol AddressBook: Sendable {
    func access() -> ContactsAccess
    /// Lets macOS ask the owner, once.
    func ask() async
    func accounts() throws -> [ContactAccount]
    func contacts(in account: ContactAccount) throws -> [SyncContact]
}

/// The contacts of this Mac. Nothing is read before a call, and only `ask` lets macOS ask.
struct AppleContacts: AddressBook {
    /// All that Contacts is asked for: no notes, picture, birthday, postal address, relation or link.
    static let keys = [CNContactGivenNameKey, CNContactFamilyNameKey, CNContactOrganizationNameKey, CNContactJobTitleKey,
                       CNContactEmailAddressesKey, CNContactPhoneNumbersKey]

    static func access(_ status: CNAuthorizationStatus) -> ContactsAccess {
        switch status {
        case .notDetermined: .unasked
        case .authorized: .all
        case .denied, .restricted: .refused
        // "Limited" is 4. macOS 26 does not have it; a later one may.
        default: status.rawValue == 4 ? .some : .refused
        }
    }

    func access() -> ContactsAccess { Self.access(CNContactStore.authorizationStatus(for: .contacts)) }

    func ask() async { _ = try? await CNContactStore().requestAccess(for: .contacts) }

    func accounts() throws -> [ContactAccount] {
        try CNContactStore().containers(matching: nil).map {
            ContactAccount(id: $0.identifier, name: $0.name, kind: $0.type == .local ? .local : $0.type == .cardDAV ? .cardDAV : .other)
        }
    }

    /// One account, without Apple's unified cards: those join in people and fields of the other accounts.
    static func request(_ account: ContactAccount) -> CNContactFetchRequest {
        let request = CNContactFetchRequest(keysToFetch: keys as [NSString])
        request.predicate = CNContact.predicateForContactsInContainer(withIdentifier: account.id)
        request.unifyResults = false
        return request
    }

    func contacts(in account: ContactAccount) throws -> [SyncContact] {
        var found: [SyncContact] = []
        try CNContactStore().enumerateContacts(with: Self.request(account)) { card, _ in
            if let contact = Self.contact(card) { found.append(contact) }
        }
        return found
    }

    static func contact(_ card: CNContact) -> SyncContact? {
        SyncContact(id: card.identifier, name: [card.givenName, card.familyName].filter { !$0.isEmpty }.joined(separator: " "),
                    addresses: card.emailAddresses.map { $0.value as String }, phones: card.phoneNumbers.map { $0.value.stringValue },
                    organization: card.organizationName, title: card.jobTitle)
    }
}
#endif
