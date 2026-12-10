import Foundation
import CryptoKit

final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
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
