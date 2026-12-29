import Foundation
import VoiceMacCore

/// Why: the model comes from its public host, and the host should learn nothing about the user.
/// What: one GET for each file, without cookies, cache, account or language, and only to addresses that
/// `ModelManifest.allows`, redirects included.
/// Test: `onlyTheModelHostIsAllowed`; the download itself in scripts/remote-model-test.sh
public struct HuggingFaceHost: ModelHost {
    public enum Failure: Error { case address, answer }

    public init() {}

    public func fetch(_ url: URL, to file: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
        guard ModelManifest.allows(url) else { throw Failure.address }
        var request = URLRequest(url: url)
        request.setValue("model-download", forHTTPHeaderField: "User-Agent")
        request.setValue("en", forHTTPHeaderField: "Accept-Language")
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        let settings = URLSessionConfiguration.ephemeral
        settings.httpCookieStorage = nil
        settings.urlCache = nil
        settings.urlCredentialStorage = nil
        let transfer = Transfer(file: file, progress: progress)
        let session = URLSession(configuration: settings, delegate: transfer, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        let task = session.downloadTask(with: request)
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { done in
                transfer.done = done
                task.resume()
            }
        } onCancel: {
            task.cancel()
        }
    }
}

/// URLSession calls its delegate on one serial queue; `done` is set before the task starts.
private final class Transfer: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
    private let file: URL
    private let progress: @Sendable (Int64) -> Void
    private var failure: (any Error)?
    var done: CheckedContinuation<Void, any Error>?

    init(file: URL, progress: @escaping @Sendable (Int64) -> Void) {
        self.file = file
        self.progress = progress
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(request.url.map(ModelManifest.allows) == true ? request : nil)
    }

    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didWriteData bytesWritten: Int64,
                    totalBytesWritten: Int64, totalBytesExpectedToWrite: Int64) {
        progress(totalBytesWritten)
    }

    /// macOS deletes the file at `location` when this returns.
    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
        do {
            guard (downloadTask.response as? HTTPURLResponse)?.statusCode == 200 else { throw HuggingFaceHost.Failure.answer }
            try FileManager.default.moveItem(at: location, to: file)
        } catch {
            failure = error
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?) {
        if let error = error ?? failure { done?.resume(throwing: error) } else { done?.resume() }
        done = nil
    }
}
