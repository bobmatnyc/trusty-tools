import Foundation

public struct ReadyBuild: Equatable, Sendable {
    public let number: Int
    public let place: URL
}

/// What a check found, in the words for the user.
public enum UpdateAnswer: Equatable, Sendable {
    case ready(ReadyBuild), upToDate, failed

    public var title: String {
        switch self {
        case .ready(let build): "Build \(build.number) is ready."
        case .upToDate: "There is no newer build."
        case .failed: "The check for updates failed."
        }
    }

    public var line: String {
        switch self {
        case .ready(let build): "It is in \(build.place.path(percentEncoded: false)). Nothing was installed. \(ReadyBuild.restartLine)"
        case .upToDate: "Trusty Voice looked for builds on this Mac only."
        case .failed: "The folder for new builds or a build in it could not be read, a build is damaged or from another signer, or this copy of Trusty Voice has no signature of its own. Nothing was changed."
        }
    }
}

/// Why: a build made on this Mac should be found without a server, and a wrong one must never be offered.
/// What: looks once into one folder with a signed app per build, `build-20` and so on. The app's own Info.plist is the description,
/// because its signature covers it. Only a newer number counts, equal to that of the folder, for this processor and this macOS.
/// `signed` is asked last because it reads the whole app, and the number that is shown is the signed one. It changes nothing and
/// asks no server.
/// Test: `UpdateCheckTests`
public struct UpdateFolder: Sendable {
    private let folder: URL
    /// The number of the running build, and macOS as three numbers.
    private let running: Int, system: [Int]
    /// The description that the signature covers. Nil unless the app is whole, not changed since it was signed, and from the team
    /// of the running app.
    private let signed: @Sendable (URL) -> Description?
    private let runsHere: @Sendable (URL) -> Bool

    public init(_ folder: URL, running: Int, system: [Int], signed: @escaping @Sendable (URL) -> Description?,
                runsHere: @escaping @Sendable (URL) -> Bool) {
        self.folder = folder
        self.running = running
        self.system = system
        self.signed = signed
        self.runsHere = runsHere
    }

    public func look() -> UpdateAnswer {
        let places: [URL]
        do {
            places = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return .upToDate
        } catch {
            return .failed
        }
        var best: ReadyBuild?, isWrong = false
        for place in places {
            // A copy that is not finished has another name.
            guard let named = Self.number(in: place.lastPathComponent) else { continue }
            guard let found = Description(place) else {
                isWrong = true
                continue
            }
            guard found.number == named, found.number > max(running, best?.number ?? 0), !system.lexicographicallyPrecedes(found.system), runsHere(place) else { continue }
            // The folder can be exchanged between the two looks.
            if let sealed = signed(place), sealed == found {
                best = ReadyBuild(number: sealed.number, place: place)
            } else {
                isWrong = true
            }
        }
        return best.map { .ready($0) } ?? (isWrong ? .failed : .upToDate)
    }

    /// 20 for "build-20", and nil for every other form.
    private static func number(in name: String) -> Int? {
        guard name.hasPrefix("build-"), let number = Int(name.dropFirst(6)), number > 0, name == "build-\(number)" else { return nil }
        return number
    }

    public struct Description: Equatable, Sendable {
        static let limit = 64 * 1_024
        let number: Int, system: [Int]

        init?(_ place: URL) {
            guard let data = Self.read(place),
                  let list = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else { return nil }
            self.init(list)
        }

        /// The content of an Info.plist.
        public init?(_ list: [String: Any]) {
            guard let number = (list["CFBundleVersion"] as? String).flatMap({ Int($0) }),
                  let system = list["LSMinimumSystemVersion"] as? String else { return nil }
            let parts = system.split(separator: ".").map { Int($0) }
            guard !parts.isEmpty, !parts.contains(nil) else { return nil }
            self.number = number
            self.system = parts.compactMap { $0 }
        }

        /// It is read before the signature is checked, so it can be anything. Only a plain file in plain folders counts, and
        /// never more than `limit` bytes; ours has about 2 KB.
        private static func read(_ place: URL) -> Data? {
            let contents = place.appending(path: "Contents")
            // Without a slash at the end, which would follow a link.
            for folder in [place.path, contents.path] {
                guard let kind = try? FileManager.default.attributesOfItem(atPath: folder)[.type] as? FileAttributeType,
                      kind == .typeDirectory else { return nil }
            }
            // A pipe must not hold the check.
            let number = open(contents.path + "/Info.plist", O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
            guard number >= 0 else { return nil }
            let file = FileHandle(fileDescriptor: number, closeOnDealloc: true)
            var info = stat()
            guard fstat(number, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size <= limit,
                  let data = try? file.read(upToCount: limit + 1), data.count <= limit else { return nil }
            return data
        }
    }
}

extension DictationController {
    /// The answer comes in a window of its own, which must not come over a dictation.
    public var canCheckForUpdates: Bool {
        guard draft == nil, desk.holder == nil else { return false }
        switch phase {
        case .idle, .notice, .held: return true
        case .starting, .preparing, .recording, .transcribing, .inserting: return false
        }
    }
}
