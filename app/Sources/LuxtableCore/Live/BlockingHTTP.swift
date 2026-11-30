import LuxtableFFI
import Foundation

/// One blocking request over `URLSession`, shared by the Rust HTTP seams
/// (`URLSessionHTTP` for Google Photos, `URLSessionImmichHTTP`, `URLSessionArchiveHTTP`),
/// which Rust calls on a worker thread:
/// - only the URL schemes (and, for plain http, hosts) the caller's `Schemes` allow;
/// - redirects are refused (the 3xx comes back as the answer), so a key, a bearer token
///   or a signed request never follows one to another host;
/// - no cookies are sent or kept;
/// - an answer is at most `maxResponseBytes` and takes at most `deadline` in all (the
///   request's own `timeout` only counts silence): a server that never stops sending, or
///   sends a byte now and then, fails the request instead of filling memory or holding
///   the caller's thread;
/// - a request other than GET or HEAD always carries a body, an empty one included, so
///   it goes out with `Content-Length: 0` (S3 answers 411 to a `PUT` without one).
public struct BlockingHTTP: Sendable {
    /// Which URLs a caller may send to.
    public enum Schemes: Sendable {
        case httpsOnly
        /// https, or plain http to a host on this network only (`allowsPlainHTTP`): a MinIO
        /// or an Immich on the local network often has no TLS.
        case httpsOrLocalHTTP
    }

    /// The largest answer taken (the biggest real ones, a full list or search page, are a few MB).
    public static let defaultMaxResponseBytes = 64 << 20
    /// The longest one request may take in all (an 8 MB upload part on a slow uplink fits).
    public static let defaultDeadline: TimeInterval = 15 * 60

    public struct Answer: Sendable {
        public var status: UInt16
        public var headers: [(name: String, value: String)]
        public var body: Data
    }

    let session: URLSession
    let schemes: Schemes
    let timeout: TimeInterval
    let maxResponseBytes: Int
    let deadline: TimeInterval

    public init(session: URLSession, schemes: Schemes, timeout: TimeInterval,
                maxResponseBytes: Int = BlockingHTTP.defaultMaxResponseBytes,
                deadline: TimeInterval = BlockingHTTP.defaultDeadline) {
        self.session = session
        self.schemes = schemes
        self.timeout = timeout
        self.maxResponseBytes = maxResponseBytes
        self.deadline = deadline
    }

    /// An ephemeral session that keeps no cookies and no cache.
    public static func makeSession() -> URLSession {
        URLSession(configuration: makeConfiguration())
    }

    /// `makeSession`'s configuration, for a caller that changes more.
    public static func makeConfiguration() -> URLSessionConfiguration {
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.httpCookieAcceptPolicy = .never
        c.urlCache = nil
        return c
    }

    /// Whether plain http may go to `host`: a loopback, private (RFC 1918) or link-local
    /// IPv4 address, `localhost`, a `.local` name or a single-label name (lt-archive's
    /// `plain_http_allowed`).
    static func allowsPlainHTTP(host: String) -> Bool {
        let name = host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]."))
        if name.isEmpty { return false }
        if name.contains(":") { return name == "::1" }
        let parts = name.split(separator: ".", omittingEmptySubsequences: false)
        if parts.allSatisfy({ !$0.isEmpty && $0.allSatisfy(\.isASCII) && $0.allSatisfy(\.isNumber) }) {
            let octets = parts.compactMap { UInt8($0) }
            guard parts.count == 4, octets.count == 4 else { return false }
            return octets[0] == 127 || octets[0] == 10 || (octets[0] == 172 && (16...31).contains(octets[1]))
                || (octets[0] == 192 && octets[1] == 168) || (octets[0] == 169 && octets[1] == 254)
        }
        return name == "localhost" || parts.count == 1 || parts.last == "local" || parts.last == "localhost"
    }

    /// Why `url` may not be requested, in words (nil: it may).
    func problem(_ url: URL, raw: String) -> String? {
        guard let scheme = url.scheme?.lowercased(), let host = url.host, !host.isEmpty else {
            return "bad URL \(raw)"
        }
        switch (scheme, schemes) {
        case ("https", _): return nil
        case ("http", .httpsOrLocalHTTP) where Self.allowsPlainHTTP(host: host): return nil
        case ("http", .httpsOrLocalHTTP):
            return "http:// is only for a server on this network; use https:// for \(host)"
        default: return "bad URL \(raw)"
        }
    }

    /// The `URLRequest` for one call (checked by `problem` first).
    func request(method: String, url: URL, headers: [(String, String)], body: Data) -> URLRequest {
        var r = URLRequest(url: url, timeoutInterval: timeout)
        r.httpMethod = method
        r.httpShouldHandleCookies = false
        for (name, value) in headers { r.setValue(value, forHTTPHeaderField: name) }
        if method != "GET" && method != "HEAD" { r.httpBody = body }
        return r
    }

    /// Send one request and wait for the answer. A disallowed URL is `InvalidArgument`
    /// (nothing is sent); no answer, one that is too large or one that takes too long is `Io`.
    public func send(method: String, url raw: String, headers: [(String, String)], body: Data) throws -> Answer {
        guard let url = URL(string: raw) else { throw DsError.InvalidArgument(message: "bad URL \(raw)") }
        if let why = problem(url, raw: raw) { throw DsError.InvalidArgument(message: why) }
        let answer = AnswerCollector(maxBytes: maxResponseBytes)
        let task = session.dataTask(with: request(method: method, url: url, headers: headers, body: body))
        task.delegate = answer
        task.resume()
        guard answer.done.wait(timeout: .now() + deadline) == .success else {
            task.cancel()
            throw DsError.Io(message: "no complete answer within \(Int(deadline)) s")
        }
        let (data, response, error, tooLarge) = answer.get()
        if tooLarge { throw DsError.Io(message: "the answer was larger than \(maxResponseBytes >> 20) MB") }
        guard error == nil, let http = response as? HTTPURLResponse else {
            throw DsError.Io(message: error?.localizedDescription ?? "no answer")
        }
        let headers = http.allHeaderFields.compactMap { k, v in (k as? String).map { (name: $0, value: "\(v)") } }
        return Answer(status: UInt16(clamping: http.statusCode), headers: headers, body: data)
    }
}

/// One task's answer, collected as it arrives: redirects are refused (the redirect
/// response itself completes the task), and the task is cancelled once the body is
/// larger than `maxBytes`.
final class AnswerCollector: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    let done = DispatchSemaphore(value: 0)
    private let maxBytes: Int
    private let lock = NSLock()
    private var data = Data()
    private var response: URLResponse?
    private var error: Error?
    private var tooLarge = false

    init(maxBytes: Int) { self.maxBytes = maxBytes }

    func get() -> (Data, URLResponse?, Error?, Bool) { lock.withLock { (data, response, error, tooLarge) } }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        let over = lock.withLock { () -> Bool in
            self.data.append(data)
            if self.data.count > maxBytes { tooLarge = true }
            return tooLarge
        }
        if over { dataTask.cancel() }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        lock.withLock {
            response = task.response
            // Cancelled by us for its size: that is the failure, not "cancelled".
            self.error = tooLarge ? nil : error
        }
        done.signal()
    }
}

/// Refuses every redirect: the redirect response itself completes the task.
final class NoRedirects: NSObject, URLSessionTaskDelegate, Sendable {
    static let shared = NoRedirects()

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
