import Foundation
import LocalSpeech

/// Why: the rules are tested without a real keyboard, microphone, clipboard or permission.
/// What: every system part the app uses, as the smallest protocol the rules need.
/// Test: `Fakes.swift` stands in for all of them.
public enum HotKeyID: UInt32, Sendable { case toggle = 1, cancel = 2 }

@MainActor public protocol HotKeys: AnyObject {
    /// False when macOS refuses the key. A key registered with the same ID before is replaced.
    func register(_ id: HotKeyID, keyCode: UInt16, modifiers: Shortcut.Modifiers,
                  action: @escaping @MainActor () -> Void) -> Bool
    func unregister(_ id: HotKeyID)
}

public enum Permission: Sendable { case granted, denied, notAsked }

@MainActor public protocol Permissions: AnyObject {
    var microphone: Permission { get }
    func askForMicrophone() async -> Bool
    var accessibility: Bool { get }
}

/// One place where text can go. `id` is equal only for the same field of the same app.
public struct Field: Equatable, Sendable {
    public let id: Int
    public let isSecure: Bool
    public let isEditable: Bool
    /// Changes when the content or the caret changes; nil when the app does not tell.
    public let mark: Int?
    /// The name macOS has for this kind of element; for the line that says why nothing was inserted.
    public let role: String?
    /// In a window of this app.
    public let isOwn: Bool

    public init(id: Int, isSecure: Bool, isEditable: Bool, mark: Int?, role: String? = nil, isOwn: Bool = false) {
        self.id = id
        self.isSecure = isSecure
        self.isEditable = isEditable
        self.mark = mark
        self.role = role
        self.isOwn = isOwn
    }
}

@MainActor public protocol FocusReader: AnyObject {
    /// The field with the keyboard focus right now; nil when there is none or it cannot be read.
    func focusedField() -> Field?
    /// The kind of the place with the keyboard focus, without its text. It must be quick and change nothing in the app in front.
    func focusedPlace() -> FocusedPlace?
    /// Whether a password field has the focus at this moment. The answer can come later, and the main thread never waits for it.
    /// `unknown` after an error or a time-out, or when it is not sure which place was asked.
    func askForSecureField() -> Task<SecureAnswer, Never>
    /// Some app protects the keyboard, as password fields do. Known without Accessibility.
    var isKeyboardProtected: Bool { get }
    /// The app in front, also when its fields cannot be read.
    func frontApp() -> Int32?
    /// How the app in front was built, which decides how it is asked to show its fields.
    func frontAppKind() -> AppKind
    /// Asks the app in front, which may hide its fields, to show them. Waits so many seconds at most for its answer.
    func reveal(_ method: FieldSwitch, within seconds: Float)
    /// Key presses and clicks on this Mac so far; a number only.
    var inputCount: Int { get }
}

extension FocusReader {
    /// For a dictation.
    func reveal(_ method: FieldSwitch) { reveal(method, within: 0.5) }
}

/// Content of a clipboard: for each item its types with their data, in order.
public typealias ClipboardContent = [[(type: String, data: Data)]]

@MainActor public protocol Clipboard: AnyObject {
    var changeCount: Int { get }
    /// Nil when some of the content cannot be read, so that it could not be put back either.
    func content() -> ClipboardContent?
    /// Puts text there, marked as transient for clipboard managers.
    func writeTransient(_ text: String) -> Bool
    /// Puts text there as an ordinary copy by the user.
    func write(_ text: String) -> Bool
    func restore(_ content: ClipboardContent)
}

@MainActor public protocol PasteKey: AnyObject {
    /// Presses Command-V once. False when the key could not be sent at all.
    func press() -> Bool
}

/// Short pieces of sound, measured for the picture.
public typealias Levels = [SoundFrame]

/// Sound on its way from the microphone to the transcriber. Only the adapters look inside.
public protocol Sound: Sendable {}

@MainActor public protocol Microphone: AnyObject {
    /// Never writes a file. `broke` tells that the input is gone. A `stop` before this returns closes
    /// the input too, and this throws then.
    func start(levels: @escaping @MainActor (Levels) -> Void,
               broke: @escaping @MainActor () -> Void) async throws -> any Sound
    /// Closes the microphone after the sound up to now was handed on. Safe when not started. It takes
    /// the open input before it returns, so it never closes a later one; the task ends when it is closed.
    @discardableResult func stop() -> Task<Void, Never>
}

/// `isComplete` is false when recognition stopped before the end of the sound.
public struct Transcript: Equatable, Sendable {
    public let text: String
    public let isComplete: Bool
    /// It is not complete because the recording reached the limit of the engine.
    public let isTooLong: Bool
    /// Some words may be wrong or invented, so the user must look at the text first.
    public let isUncertain: Bool
    /// The engine may have lost a word of an uncertain text.
    public let mayMissWords: Bool
    /// Each reason why it is uncertain, for the log and the words of the notice.
    public let doubts: Set<Doubt>
    /// For the log. Nothing is decided by them from here on.
    public let numbers: RecognitionNumbers
    public init(text: String, isComplete: Bool, isTooLong: Bool = false, isUncertain: Bool = false,
                mayMissWords: Bool = false, doubts: Set<Doubt> = [], numbers: RecognitionNumbers = RecognitionNumbers()) {
        self.text = text
        self.isComplete = isComplete
        self.isTooLong = isTooLong
        self.isUncertain = isUncertain
        self.mayMissWords = mayMissWords
        self.doubts = doubts
        self.numbers = numbers
    }

    /// Every doubt is about quiet sound. A part without an end is not enough: only its start was measured.
    public var isOnlyTooQuiet: Bool {
        !doubts.isDisjoint(with: [.quietRecording, .quietPart])
            && doubts.isSubset(of: [.quietRecording, .quietPart, .quietPartWithoutEnd])
    }
}

@MainActor public protocol Transcriber: AnyObject {
    /// At each start of the app: deletes what a quit left of a download, but no download that runs.
    func removeLeftovers() async
    /// Looks only: it neither loads nor downloads.
    func model() async -> SpeechModel
    /// Only after the user's click. Reports 0...1. Ends early when its task is cancelled.
    func download(_ progress: @escaping @MainActor (Double) -> Void) async throws
    /// Loads what `model` calls `needsPreparing`; `begin` can use sound afterwards. It can take minutes.
    func prepare() async throws
    /// The user chose another engine. Gives the memory back, also when a `prepare` ends later.
    func unload()
    /// Size of the files that `remove` deletes; nil when they belong to macOS.
    var removableBytes: Int64? { get }
    func remove() async throws
    /// `broke` tells that recognition ended by itself. A `cancel` or another `begin` before this returns
    /// ends this one; it may then return late, but it must not touch the newer one.
    func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws
    /// Call after the microphone stopped.
    func finish() async -> Transcript
    /// Throws the sound and the words away. Like `stop`, it takes its session before it returns.
    @discardableResult func cancel() -> Task<Void, Never>
}

/// For an engine that macOS keeps ready by itself.
extension Transcriber {
    public func removeLeftovers() async {}
    public func prepare() async throws {}
    public func unload() {}
    public var removableBytes: Int64? { nil }
    public func remove() async throws {}
}

/// Why: a log must not be able to hold dictated words.
/// What: fixed cases and numbers only; there is no place for a string.
/// Test: `theLogHoldsNoDictatedWords`
public enum LogEvent: Equatable, Sendable {
    case started, stopped, cancelled, inserted, unconfirmed, nothingHeard
    case held(Reason)
    /// After `held(.noField)`.
    case noField(NoFieldCause)
    /// After `held(.uncertain)`, `held(.tooQuiet)` and `held(.noPause)`, one for each reason.
    case doubt(Doubt)
    /// After the events of a dictation with Whisper that has a text. Never when a password field is or may be near.
    case recognized(LoggedNumbers)
    /// Nobody knows whether a password field had the focus at the stop, so the text is not in the list.
    case passwordUnknown
    /// The shortcut or the button did nothing.
    case ignoredPress(IgnoredPress)
    case shortcutRefused, shortcutChanged
    case microphoneFailed(code: Int), recognitionFailed(code: Int), downloadFailed(code: Int)
    case prepareFailed(code: Int), removeFailed(code: Int)
    /// Calls from other apps are then all refused.
    case scriptDictionaryMissing
}

/// Why: the limits for quiet speech need the levels of a real microphone, but no sound and no word.
/// What: rounded numbers. Nil when a number is missing.
/// Test: `QuietSpeechTests`
public struct LoggedNumbers: Equatable, Sendable {
    /// Below full scale.
    public let loudestDecibels: Int?, backgroundDecibels: Int?
    public let noSpeechPercent: Int?
    public let meanLogProbability: Double?, compression: Double?, temperature: Double?
    /// False when the text was held, also when nobody knows whether it arrived.
    public let isInserted: Bool
    /// What the rule for quiet speech says about the sound and the words, whether it is switched on or not.
    /// Nil when the recording was not quiet.
    public let quietRule: QuietVerdict?

    public init(_ numbers: RecognitionNumbers, isInserted: Bool) {
        func whole(_ value: Double?) -> Int? { value.flatMap { Int(exactly: $0.rounded()) } }
        func decibels(_ level: Float?) -> Int? { whole(level.map { 20 * log10(Double($0)) }) }
        func hundredths(_ value: Float?) -> Double? { whole(value.map { Double($0) * 100 }).map { Double($0) / 100 } }
        loudestDecibels = decibels(numbers.loudest)
        backgroundDecibels = decibels(numbers.background)
        noSpeechPercent = whole(numbers.noSpeech.map { Double($0) * 100 })
        meanLogProbability = hundredths(numbers.meanLogProbability)
        compression = hundredths(numbers.compression)
        temperature = hundredths(numbers.temperature)
        self.isInserted = isInserted
        quietRule = numbers.quietVerdict
    }
}

/// What the app was busy with. `textKept`: the user has to copy or discard a text first.
public enum IgnoredPress: Sendable { case textKept, starting, preparing, writing, inserting, quitQuestion }

@MainActor public protocol EventLog: AnyObject {
    func note(_ event: LogEvent)
}
