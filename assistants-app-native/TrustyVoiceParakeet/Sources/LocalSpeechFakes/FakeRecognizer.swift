import Foundation
import LocalSpeech

public struct FakeFault: Error { public init() {} }

/// Core ML in small: a hanging call does not end when it is cancelled.
@MainActor public final class FakeRecognizer: Recognizer {
    public nonisolated let minimumSamples = 4_800
    public var words = "late words"
    public var fails = false
    public var loadFails = false
    public var loadHangs = false
    public var textHangs = false
    public private(set) var loads = 0
    public private(set) var isLoaded = false
    public private(set) var heard: [[Float]] = []
    private var held: [CheckedContinuation<Void, Never>] = []
    public var isHanging: Bool { !held.isEmpty }

    public init() {}

    public func release() {
        loadHangs = false
        textHangs = false
        held.forEach { $0.resume() }
        held = []
    }

    public func load(from folder: URL) async throws {
        loads += 1
        if loadHangs { await withCheckedContinuation { held.append($0) } }
        if loadFails { throw FakeFault() }
        isLoaded = true
    }

    public func unload() async { isLoaded = false }

    public func text(of samples: [Float]) async throws -> String {
        heard.append(samples)
        let words = words
        if textHangs { await withCheckedContinuation { held.append($0) } }
        if fails { throw FakeFault() }
        return words
    }
}
