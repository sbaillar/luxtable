import Foundation
import Synchronization

/// Answers any `nl9.stub.invalid` request with 418 "stub" (Jev transport test, no network);
/// `/moved` answers with a redirect to `/elsewhere` on another host.
final class Nl9StubProtocol: URLProtocol, @unchecked Sendable {
    /// The paths asked for.
    static let seen = Mutex<[String]>([])

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "nl9.stub.invalid" || request.url?.host == "elsewhere.stub.invalid"
    }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.seen.withLock { $0.append(request.url?.path ?? "") }
        if request.url?.path == "/moved" {
            let to = URL(string: "https://elsewhere.stub.invalid/elsewhere")!
            let r = HTTPURLResponse(url: request.url!, statusCode: 307, httpVersion: nil,
                                    headerFields: ["Location": to.absoluteString])!
            client?.urlProtocol(self, wasRedirectedTo: URLRequest(url: to), redirectResponse: r)
            // Not followed: the redirect itself is the answer.
            client?.urlProtocol(self, didReceive: r, cacheStoragePolicy: .notAllowed)
            client?.urlProtocolDidFinishLoading(self)
            return
        }
        let r = HTTPURLResponse(url: request.url!, statusCode: 418, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: r, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("stub".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}
