import Foundation
import CryptoKit
import os

final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

/// Why: creating a task on an invalidated `URLSession` raises an exception that Swift cannot catch,
/// and `URLSession` creates that task on its own executor, after any check a caller makes (#14210).
/// What: registers each request under a lock. `invalidateAndCancel` refuses later requests, cancels
/// the registered ones, and invalidates the `URLSession` only after the last of them has returned.
///
/// On a phone session each request first lets `fresh` renew a handle that is about to expire (#13125).
/// The transport also recovers from a 401. A request signed with an older handle is
/// signed again before it goes out. A 401 asks for one renewal and sends the request once more; the
/// gateway answers a 401 before it forwards anything, so no message is sent twice. A declined renewal
/// or a second 401 calls `refuse`. An error during the renewal reaches the caller.
///
/// While the iPhone is locked, `pause` ends every request and open stream and refuses new ones; `resume` allows them again.
/// Test: `testALockEndsARunningRequestAndRefusesLaterOnes`, `testNothingIsSignedOrSentWhileTheDeviceIsLocked`,
/// `testUnauthorizedIsRetriedOnceAndNeverMore`,
/// `testSecondUnauthorizedLocks`, `testRequestSignedBeforeRenewalIsSentWithCurrentHandle`.
final class SessionTransport: Sendable {
    struct Recovery: Sendable {
        /// Renews a handle near its end; whatever comes of it, the request goes on.
        var fresh: @Sendable () async -> Void = {}
        let handle: @Sendable () -> String?
        let resign: @Sendable (URLRequest) throws -> URLRequest
        /// True when a newer handle than `failed` is in place; false when the gateway or the window declined.
        let renew: @Sendable (_ failed: String) async throws -> Bool
        let refuse: @Sendable () -> Void
    }
    private struct State {
        var closed = false
        var paused = false
        var running: [UUID: @Sendable () -> Void] = [:]
        /// Streams whose headers arrived; they are no longer in `running`.
        var streams: [URLSessionTask] = []
        var recovery: Recovery?
    }
    private let session: URLSession
    private let state = OSAllocatedUnfairLock(initialState: State())

    init(configuration: URLSessionConfiguration) {
        session = URLSession(configuration: configuration, delegate: NoRedirect(), delegateQueue: nil)
    }

    func recover(with recovery: Recovery) { state.withLock { $0.recovery = recovery } }

    /// For a running turn that sends no request of its own.
    func keepFresh() async { await state.withLock { $0.recovery }?.fresh() }

    func data(for request: URLRequest) async throws -> (Data, URLResponse) {
        try await send(request) { request in try await self.run { try await $0.data(for: request) } }
    }

    /// Returns at the response headers. Invalidation or a pause ends the open stream.
    func bytes(for request: URLRequest) async throws -> (URLSession.AsyncBytes, URLResponse) {
        try await send(request) { request in
            let answer: (URLSession.AsyncBytes, URLResponse) = try await self.run { try await $0.bytes(for: request) }
            self.opened(answer.0.task)
            return answer
        }
    }

    private func opened(_ stream: URLSessionTask) {
        let late = state.withLock { state -> Bool in
            state.streams.removeAll { $0.state != .running }
            if !state.paused { state.streams.append(stream) }
            return state.paused
        }
        if late { stream.cancel() }
    }

    func pause() {
        let (running, streams) = state.withLock { state -> ([@Sendable () -> Void], [URLSessionTask]) in
            let ended = (Array(state.running.values), state.streams)
            state.paused = true
            state.streams = []
            return ended
        }
        for cancel in running { cancel() }
        for stream in streams { stream.cancel() }
    }

    func resume() { state.withLock { $0.paused = false } }

    private func send<T: Sendable>(_ request: URLRequest,
                                   _ load: @Sendable (URLRequest) async throws -> (T, URLResponse)) async throws -> (T, URLResponse) {
        // A renewal's own requests carry no handle, so they never start another renewal.
        guard let recovery = state.withLock({ $0.recovery }),
              let signed = request.value(forHTTPHeaderField: "X-TA-Session") else { return try await load(request) }
        await recovery.fresh()
        var current = request
        if signed != recovery.handle() { current = try recovery.resign(request) }
        let first = try await load(current)
        guard (first.1 as? HTTPURLResponse)?.statusCode == 401 else { return first }
        guard try await recovery.renew(current.value(forHTTPHeaderField: "X-TA-Session") ?? "") else {
            recovery.refuse()
            return first
        }
        let second = try await load(recovery.resign(current))
        if (second.1 as? HTTPURLResponse)?.statusCode == 401 { recovery.refuse() }
        return second
    }

    func invalidateAndCancel() {
        let running = state.withLock { state in
            state.closed = true
            return Array(state.running.values)
        }
        if running.isEmpty { session.invalidateAndCancel() }
        // Outside the lock: a cancelled request takes the lock when it finishes.
        for cancel in running { cancel() }
    }

    private func run<T: Sendable>(_ start: @escaping @Sendable (URLSession) async throws -> T) async throws -> T {
        let id = UUID()
        let task: Task<T, any Error> = try state.withLock { state in
            guard !state.closed, !state.paused else { throw URLError(.cancelled) }
            let task = Task<T, any Error> {
                defer { self.finished(id) }
                if Task.isCancelled { throw URLError(.cancelled) }
                return try await start(self.session)
            }
            state.running[id] = { task.cancel() }
            return task
        }
        return try await withTaskCancellationHandler { try await task.value } onCancel: { task.cancel() }
    }

    private func finished(_ id: UUID) {
        let last = state.withLock { state in
            state.running[id] = nil
            return state.closed && state.running.isEmpty
        }
        if last { session.invalidateAndCancel() }
    }
}

extension NativeSession {
    /// Signs with the handle current now. The sign-in window refuses after the cap, the away time or a lock (#13125 B-3.1).
    /// Test: `testSigningRefusedAndHandlerCalledOnceAfterCap`.
    func signed(_ request: URLRequest) throws -> URLRequest {
        guard let url = request.url, url.host == base.host, url.port == base.port,
              url.scheme == base.scheme, url.query == nil else { throw ChatError("Unexpected TA destination.") }
        var request = request
        let nonce = UUID().uuidString
        let handle = challenge // Read once: a renewal can replace it before the header is set.
        let digest = SHA256.hash(data: request.httpBody ?? Data()).map { String(format: "%02x", $0) }.joined()
        let text = ["ta-request-v1", handle, nonce, request.httpMethod ?? "GET",
                    url.path(percentEncoded: true), digest].joined(separator: "\n")
        let signature = try authority.signing { try signer.signature(for: Data(text.utf8)) }
        request.setValue(signature.derRepresentation.base64EncodedString(), forHTTPHeaderField: "X-TA-Signature")
        request.setValue(nonce, forHTTPHeaderField: "X-TA-Nonce")
        // PAIRED_DEVICE: Trusty Voice for the Mac, which pairs as the iPhone does (#14807).
        #if os(iOS) || PAIRED_DEVICE
        if mobileSession { request.setValue(handle, forHTTPHeaderField: "X-TA-Session") }
        #endif
        return request
    }

}
