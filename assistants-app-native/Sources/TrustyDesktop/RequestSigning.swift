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
/// Test: `testALockEndsARunningRequestAndRefusesLaterOnes`.
final class SessionTransport: Sendable {
    private struct State {
        var closed = false
        var running: [UUID: @Sendable () -> Void] = [:]
    }
    private let session: URLSession
    private let state = OSAllocatedUnfairLock(initialState: State())

    init(configuration: URLSessionConfiguration) {
        session = URLSession(configuration: configuration, delegate: NoRedirect(), delegateQueue: nil)
    }

    func data(for request: URLRequest) async throws -> (Data, URLResponse) {
        try await run { try await $0.data(for: request) }
    }

    /// Returns at the response headers. Invalidation ends the open stream.
    func bytes(for request: URLRequest) async throws -> (URLSession.AsyncBytes, URLResponse) {
        try await run { try await $0.bytes(for: request) }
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
            guard !state.closed else { throw URLError(.cancelled) }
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
    func signed(_ request: URLRequest) throws -> URLRequest {
        guard let url = request.url, url.host == base.host, url.port == base.port,
              url.scheme == base.scheme, url.query == nil else { throw ChatError("Unexpected TA destination.") }
        var request = request
        let nonce = UUID().uuidString
        let digest = SHA256.hash(data: request.httpBody ?? Data()).map { String(format: "%02x", $0) }.joined()
        let text = ["ta-request-v1", challenge, nonce, request.httpMethod ?? "GET",
                    url.path(percentEncoded: true), digest].joined(separator: "\n")
        let signature = try signer.signature(for: Data(text.utf8))
        request.setValue(signature.derRepresentation.base64EncodedString(), forHTTPHeaderField: "X-TA-Signature")
        request.setValue(nonce, forHTTPHeaderField: "X-TA-Nonce")
        #if os(iOS)
        if mobileSession { request.setValue(challenge, forHTTPHeaderField: "X-TA-Session") }
        #endif
        return request
    }

}
