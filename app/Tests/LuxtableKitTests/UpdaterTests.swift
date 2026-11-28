import CryptoKit
import LuxtableCore
import Foundation
import Testing
@testable import LuxtableMac

/// Versions, the releases feed, release notes, and the updater's checks, schedule,
/// download, verification and install hand-off (`Updater`).
@MainActor
@Suite(.serialized) struct UpdaterTests {
    // MARK: - Fixtures

    /// A releases list shaped like GitHub's (`GET /repos/…/releases`): a draft, two betas, the
    /// current release, an older one without its digest, and the RAW helper's release.
    static func feedJSON(sha: String = String(repeating: "a", count: 64), size: Int64 = 1000,
                         extra: [[String: Any]] = []) throws -> Data {
        func release(_ tag: String, prerelease: Bool = false, draft: Bool = false, body: String = "## What's new\n\n- **Thing.** Did it.\n\n## Install\n\nUnzip.",
                     asset: String? = nil, digest: String?? = nil) -> [String: Any] {
            let v = tag.dropFirst()
            let name = asset ?? "Luxtable-\(v)-macos-arm64.zip"
            var a: [String: Any] = ["name": name, "size": size,
                                    "browser_download_url": "https://github.com/sbaillar/luxtable/releases/download/\(tag)/\(name)"]
            switch digest {
            case .none: a["digest"] = "sha256:\(sha)"
            case .some(.some(let d)): a["digest"] = d
            case .some(.none): break
            }
            return ["tag_name": tag, "prerelease": prerelease, "draft": draft, "body": body,
                    "html_url": "https://github.com/sbaillar/luxtable/releases/tag/\(tag)", "assets": [a]]
        }
        let list: [[String: Any]] = extra + [
            release("v0.3.0", draft: true),
            release("v0.1.19-beta.2", prerelease: true, body: "## What's new\n\n- Beta two.\n"),
            release("v0.1.19-beta.1", prerelease: true),
            release("v0.1.18"),
            release("v0.1.17", digest: .some(nil)),
            ["tag_name": "rawler-helper-1", "prerelease": false, "draft": false, "body": "helper",
             "assets": [["name": "luxtable-rawler-macos-arm64", "size": 5_787_312, "digest": "sha256:\(sha)",
                         "browser_download_url": "https://github.com/sbaillar/luxtable/releases/download/rawler-helper-1/luxtable-rawler-macos-arm64"]]],
        ]
        return try JSONSerialization.data(withJSONObject: list)
    }

    struct Feed: ReleaseFetching {
        let data: Data?
        let calls = Counter()
        func releases() async throws -> Data {
            calls.add()
            guard let data else { throw UpdateError("offline") }
            return data
        }
    }

    final class Counter: @unchecked Sendable {
        private let lock = NSLock()
        private var n = 0
        var count: Int { lock.withLock { n } }
        func add() { lock.withLock { n += 1 } }
    }

    /// What the updater asked of the system.
    final class System: @unchecked Sendable {
        private let lock = NSLock()
        private var _spawned: [(String, [String])] = []
        private var _revealed: [URL] = []
        private var _terminated = 0
        var spawned: [(String, [String])] { lock.withLock { _spawned } }
        var revealed: [URL] { lock.withLock { _revealed } }
        var terminated: Int { lock.withLock { _terminated } }

        /// `releaseSigned`: what the signer check answers. `liveChecks`: the real signature
        /// and signer checks (codesign) instead.
        func tools(signature: String? = nil, releaseSigned: Bool = true, liveChecks: Bool = false) -> UpdateTools {
            var t = UpdateTools(unzip: UpdateTools.live.unzip,
                                verifySignature: { _ in if let signature { throw UpdateError(signature) } },
                                spawn: { s, a in self.lock.withLock { self._spawned.append((s, a)) } },
                                reveal: { u in self.lock.withLock { self._revealed.append(u) } },
                                terminate: { self.lock.withLock { self._terminated += 1 } })
            t.satisfies = { _, _ in releaseSigned }
            if liveChecks {
                t.verifySignature = UpdateTools.live.verifySignature
                t.satisfies = UpdateTools.live.satisfies
            }
            return t
        }
    }

    struct Serves: ModelDownloader {
        let data: Data
        func download(_ url: URL, to destination: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
            try data.write(to: destination)
            progress(Int64(data.count))
        }
    }

    struct Stalls: ModelDownloader {
        func download(_ url: URL, to destination: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
            progress(1)
            while true { try await Task.sleep(for: .milliseconds(5)) }
        }
    }

    final class Clock: @unchecked Sendable {
        private let lock = NSLock()
        private var t = Date(timeIntervalSince1970: 1_800_000_000)
        var now: Date { lock.withLock { t } }
        func advance(hours: Double) { lock.withLock { t += hours * 3600 } }
    }

    static func temp(_ name: String, under parent: URL = FileManager.default.temporaryDirectory) -> URL {
        let u = parent.appendingPathComponent("lt-upd-\(name)-\(UUID())", isDirectory: true)
        try? FileManager.default.createDirectory(at: u, withIntermediateDirectories: true)
        return u
    }

    static func defaults() -> UserDefaults {
        let name = "lt-updater-\(UUID())"
        let d = UserDefaults(suiteName: name)!
        d.removePersistentDomain(forName: name)
        return d
    }

    /// A fake app bundle: Info.plist with `id` and `version`, a script for an executable
    /// (`binary`: a real program instead, which carries its signature inside like Luxtable's).
    @discardableResult
    static func fakeApp(at url: URL, id: String = "app.test.luxtable", version: String, marker: String = "",
                        binary: Bool = false) throws -> URL {
        let fm = FileManager.default
        try fm.createDirectory(at: url.appendingPathComponent("Contents/MacOS"), withIntermediateDirectories: true)
        let plist: [String: Any] = ["CFBundleIdentifier": id, "CFBundleShortVersionString": version,
                                    "CFBundleExecutable": "Luxtable", "CFBundlePackageType": "APPL"]
        try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            .write(to: url.appendingPathComponent("Contents/Info.plist"))
        let exe = url.appendingPathComponent("Contents/MacOS/Luxtable")
        if binary {
            try fm.copyItem(at: URL(fileURLWithPath: "/usr/bin/true"), to: exe)
        } else {
            try Data("#!/bin/sh\n# \(marker)\nexit 0\n".utf8).write(to: exe)
        }
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: exe.path)
        return url
    }

    /// Runs a program to its end; fails the test (with what it wrote to stderr) unless it exits 0.
    @discardableResult
    static func sh(_ executable: String, _ arguments: [String]) async throws -> String {
        let (status, err) = try await UpdateTools.run(executable, arguments)
        guard status == 0 else { throw UpdateError("\(executable) \(arguments.joined(separator: " ")): \(status) \(err)") }
        return err
    }

    /// A program's exit status and what it wrote to stdout.
    static func output(_ executable: String, _ arguments: [String]) throws -> (Int32, String) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: executable)
        p.arguments = arguments
        let out = Pipe()
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        try p.run()
        let data = out.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return (p.terminationStatus, String(decoding: data, as: UTF8.self))
    }

    static func adHocSign(_ app: URL) async throws {
        try await sh("/usr/bin/codesign", ["--force", "--sign", "-", app.path])
    }

    /// A throwaway self-signed code-signing identity, made the way
    /// `scripts/make-signing-identity.sh` makes Luxtable's, but in its own keychain file under
    /// `dir`: never the login keychain, never the keychain search list, and trusted by nothing
    /// (as Luxtable's certificate is on a user's Mac).
    struct Identity {
        let keychain: URL
        let sha1: String
        let sha256: String
        var signer: UpdateSigner { .certificate(sha1: sha1, sha256: sha256) }

        static func make(in dir: URL, name: String = "Luxtable Test Signer") async throws -> Identity {
            let file = { (n: String) in dir.appendingPathComponent(n).path }
            try Data("""
                [req]
                distinguished_name = dn
                x509_extensions = ext
                prompt = no
                [dn]
                CN = \(name)
                [ext]
                basicConstraints = critical,CA:false
                keyUsage = critical,digitalSignature
                extendedKeyUsage = critical,codeSigning

                """.utf8).write(to: dir.appendingPathComponent("openssl.cnf"))
            let ssl = "/usr/bin/openssl"
            try await UpdaterTests.sh(ssl, ["req", "-x509", "-newkey", "rsa:2048", "-passout", "pass:test", "-days", "2",
                                            "-config", file("openssl.cnf"), "-keyout", file("key.pem"), "-out", file("cert.pem")])
            let p12 = ["pkcs12", "-export", "-inkey", file("key.pem"), "-passin", "pass:test", "-in", file("cert.pem"),
                       "-name", name, "-passout", "pass:test", "-out", file("id.p12")]
            if try await UpdateTools.run(ssl, p12 + ["-legacy"]).0 != 0 { try await UpdaterTests.sh(ssl, p12) }
            try await UpdaterTests.sh(ssl, ["x509", "-in", file("cert.pem"), "-outform", "DER", "-out", file("cert.der")])
            let der = try Data(contentsOf: dir.appendingPathComponent("cert.der"))
            let hex = { (d: any Sequence<UInt8>) in d.map { String(format: "%02x", $0) }.joined() }
            let keychain = dir.appendingPathComponent("test.keychain-db")
            let security = "/usr/bin/security"
            try await UpdaterTests.sh(security, ["create-keychain", "-p", "test", keychain.path])
            try await UpdaterTests.sh(security, ["set-keychain-settings", keychain.path]) // never locks itself
            try await UpdaterTests.sh(security, ["import", file("id.p12"), "-k", keychain.path, "-P", "test", "-T", "/usr/bin/codesign"])
            // No "allow codesign to use this key?" prompt.
            try await UpdaterTests.sh(security, ["set-key-partition-list", "-S", "apple-tool:,apple:", "-s", "-k", "test", keychain.path])
            return Identity(keychain: keychain, sha1: hex(Insecure.SHA1.hash(data: der)), sha256: hex(SHA256.hash(data: der)))
        }

        /// Signs like `scripts/build-app.sh` does; `team`: with that TeamIdentifier claimed.
        func sign(_ app: URL, team: String? = nil) async throws {
            try await UpdaterTests.sh("/usr/bin/codesign", ["--force", "--options", "runtime", "--sign", sha1, "--keychain", keychain.path,
                                                            "--timestamp=none"] + (team.map { ["--team-identifier", $0] } ?? []) + [app.path])
        }
    }

    /// A zip of a fake app, made the way releases are (`ditto -c -k --keepParent`);
    /// `prepare` gets the app before it is zipped (to sign it).
    static func zipOfApp(id: String = "app.test.luxtable", version: String, binary: Bool = false,
                         prepare: (URL) async throws -> Void = { _ in }) async throws -> Data {
        let dir = temp("zip")
        defer { try? FileManager.default.removeItem(at: dir) }
        let app = try fakeApp(at: dir.appendingPathComponent("Luxtable.app"), id: id, version: version, binary: binary)
        try await prepare(app)
        let zip = dir.appendingPathComponent("a.zip")
        let (status, err) = try await UpdateTools.run("/usr/bin/ditto", ["-c", "-k", "--keepParent", app.path, zip.path])
        #expect(status == 0, "\(err)")
        return try Data(contentsOf: zip)
    }

    static func sha(_ data: Data) throws -> String {
        let f = FileManager.default.temporaryDirectory.appendingPathComponent("lt-upd-sha-\(UUID())")
        try data.write(to: f)
        defer { try? FileManager.default.removeItem(at: f) }
        return try ModelFiles.sha256(of: f)
    }

    struct Rig {
        let updater: Updater
        let support: URL
        let installed: URL
        let system: System
        let feed: Feed
        let clock: Clock
    }

    /// An updater for an app installed at `<tmp>/Applications/Luxtable.app`, version `current`.
    static func rig(current: String = "0.1.18", feed data: Data? = nil, downloader: (any ModelDownloader)? = nil,
                    signature: String? = nil, releaseSigned: Bool = true, liveChecks: Bool = false,
                    signers: [UpdateSigner] = ReleaseSigners.accepted) throws -> Rig {
        let base = temp("rig")
        let support = base.appendingPathComponent("Support", isDirectory: true)
        let installed = try fakeApp(at: base.appendingPathComponent("Applications/Luxtable.app"), version: current, marker: "old")
        let system = System()
        let feed = Feed(data: try data ?? feedJSON())
        let clock = Clock()
        let u = Updater(host: .init(bundle: installed, identifier: "app.test.luxtable", version: AppVersion(current)!),
                        defaults: defaults(), support: support, feed: feed,
                        downloader: downloader ?? Serves(data: Data()),
                        tools: system.tools(signature: signature, releaseSigned: releaseSigned, liveChecks: liveChecks),
                        signers: signers, now: { clock.now })
        return Rig(updater: u, support: support, installed: installed, system: system, feed: feed, clock: clock)
    }

    /// A rig whose feed offers `version` as a real zip of a fake app with matching digest
    /// (`zip`: that zip instead).
    static func downloadRig(version: String = "0.1.19", id: String = "app.test.luxtable", zipVersion: String? = nil,
                            digest: String? = nil, size: Int64? = nil, signature: String? = nil, releaseSigned: Bool = true,
                            zip given: Data? = nil, liveChecks: Bool = false, signers: [UpdateSigner] = ReleaseSigners.accepted,
                            downloader: (any ModelDownloader)? = nil) async throws -> Rig {
        let zip: Data
        if let given { zip = given } else { zip = try await zipOfApp(id: id, version: zipVersion ?? version) }
        let entry: [String: Any] = ["tag_name": "v\(version)", "prerelease": false, "draft": false,
                                    "body": "## What's new\n\n- New things.\n",
                                    "assets": [["name": "Luxtable-\(version)-macos-arm64.zip", "size": size ?? Int64(zip.count),
                                                "digest": "sha256:\(try digest ?? sha(zip))",
                                                "browser_download_url": "https://github.com/sbaillar/luxtable/releases/download/v\(version)/Luxtable.zip"]]]
        let feed = try JSONSerialization.data(withJSONObject: [entry])
        let r = try rig(feed: feed, downloader: downloader ?? Serves(data: zip), signature: signature,
                        releaseSigned: releaseSigned, liveChecks: liveChecks, signers: signers)
        await r.updater.check(manual: true)
        return r
    }

    // MARK: - Versions

    @Test func versionsParse() {
        #expect(AppVersion("v0.1.19-beta.1")?.description == "0.1.19-beta.1")
        #expect(AppVersion("0.1.18")?.prerelease == [])
        #expect(AppVersion("0.1.19-beta.1")?.isPrerelease == true)
        #expect(AppVersion("10.20.30")?.major == 10)
        for bad in ["", "1.2", "1.2.3.4", "v1.2.x", "1.2.3-", "1.2.3-beta..1", "rawler-helper-1", "1.2.3-bé"] {
            #expect(AppVersion(bad) == nil, "\(bad)")
        }
    }

    @Test func versionsCompareBySemver() {
        let ordered = ["0.1.9", "0.1.18", "0.1.19-alpha", "0.1.19-beta", "0.1.19-beta.1", "0.1.19-beta.2",
                       "0.1.19-beta.10", "0.1.19-beta.x", "0.1.19-rc.1", "0.1.19", "0.1.20", "0.2.0", "1.0.0"]
        let vs = ordered.map { AppVersion($0)! }
        for i in vs.indices.dropLast() {
            #expect(vs[i] < vs[i + 1], "\(vs[i]) < \(vs[i + 1])")
            #expect(!(vs[i + 1] < vs[i]))
        }
        #expect(vs.shuffled().sorted() == vs)
        #expect(AppVersion("v0.1.18") == AppVersion("0.1.18"))
        #expect(!(AppVersion("0.1.18")! < AppVersion("0.1.18")!))
    }

    // MARK: - The feed

    @Test func onlyAppReleasesWithTheMacAssetAndDigestCount() throws {
        let all = try ReleaseFeed.releases(from: Self.feedJSON())
        // The draft, v0.1.17 (no digest) and rawler-helper-1 are left out.
        #expect(all.map(\.version.description) == ["0.1.19-beta.2", "0.1.19-beta.1", "0.1.18"])
        let beta = try #require(all.first)
        #expect(beta.isPrerelease)
        #expect(beta.asset.name == "Luxtable-0.1.19-beta.2-macos-arm64.zip")
        #expect(beta.asset.sha256 == String(repeating: "a", count: 64))
        #expect(beta.asset.size == 1000)
        #expect(beta.notes == ["Beta two."])
        #expect(beta.page?.absoluteString.hasSuffix("/tag/v0.1.19-beta.2") == true)
        // A digest that isn't SHA-256, a wrong asset name or plain http: not an update.
        let odd = try Self.feedJSON(extra: [
            ["tag_name": "v9.0.0", "prerelease": false, "draft": false, "assets": [["name": "Luxtable-9.0.0-macos-arm64.zip",
                "size": 1, "digest": "md5:abc", "browser_download_url": "https://github.com/x/a.zip"]]],
            ["tag_name": "v9.0.1", "prerelease": false, "draft": false, "assets": [["name": "Luxtable-9.0.1-linux.zip",
                "size": 1, "digest": "sha256:\(String(repeating: "b", count: 64))", "browser_download_url": "https://github.com/x/a.zip"]]],
            ["tag_name": "v9.0.2", "prerelease": false, "draft": false, "assets": [["name": "Luxtable-9.0.2-macos-arm64.zip",
                "size": 1, "digest": "sha256:\(String(repeating: "b", count: 64))", "browser_download_url": "http://github.com/x/a.zip"]]],
            // Not on github.com.
            ["tag_name": "v9.0.3", "prerelease": false, "draft": false, "assets": [["name": "Luxtable-9.0.3-macos-arm64.zip",
                "size": 1, "digest": "sha256:\(String(repeating: "b", count: 64))",
                "browser_download_url": "https://github.com.example.org/x/a.zip"]]],
        ])
        #expect(try ReleaseFeed.releases(from: odd).map(\.version.description) == ["0.1.19-beta.2", "0.1.19-beta.1", "0.1.18"])
        #expect(throws: (any Error).self) { try ReleaseFeed.releases(from: Data("{}".utf8)) }
        #expect(ReleaseFeed.sha256("sha256:" + String(repeating: "A", count: 64)) == String(repeating: "a", count: 64))
        #expect(ReleaseFeed.sha256("sha256:xyz") == nil)
        #expect(ReleaseFeed.sha256(nil) == nil)
    }

    @Test func theChannelPicksTheNewest() throws {
        let all = try ReleaseFeed.releases(from: Self.feedJSON())
        let v = { AppVersion($0)! }
        #expect(ReleaseFeed.newest(all, after: v("0.1.18"), beta: false) == nil, "betas aren't offered on the stable channel")
        #expect(ReleaseFeed.newest(all, after: v("0.1.18"), beta: true)?.version == v("0.1.19-beta.2"))
        #expect(ReleaseFeed.newest(all, after: v("0.1.17"), beta: false)?.version == v("0.1.18"))
        #expect(ReleaseFeed.newest(all, after: v("0.1.19-beta.1"), beta: true)?.version == v("0.1.19-beta.2"))
        #expect(ReleaseFeed.newest(all, after: v("0.1.19-beta.2"), beta: true) == nil)
        // A beta user back on the stable channel gets the release once it's out, not another beta.
        #expect(ReleaseFeed.newest(all, after: v("0.1.19-beta.1"), beta: false) == nil)
        let release = try ReleaseFeed.releases(from: Self.feedJSON(extra: [
            ["tag_name": "v0.1.19", "prerelease": false, "draft": false, "body": "",
             "assets": [["name": "Luxtable-0.1.19-macos-arm64.zip", "size": 1, "digest": "sha256:\(String(repeating: "c", count: 64))",
                         "browser_download_url": "https://github.com/x/a.zip"]]],
        ]))
        #expect(ReleaseFeed.newest(release, after: v("0.1.19-beta.2"), beta: false)?.version == v("0.1.19"))
        #expect(ReleaseFeed.newest(release, after: v("0.1.19-beta.2"), beta: true)?.version == v("0.1.19"))
        #expect(UpdateRelease.assetName(v("0.1.19-beta.1")) == "Luxtable-0.1.19-beta.1-macos-arm64.zip")
    }

    // MARK: - Release notes

    /// The v0.1.18 release's body, shortened.
    static let realBody = """
        ## What's new

        - **RAW helper.** rawler (LGPL-2.1) is no longer built into Luxtable. It's a separate, optional program, `luxtable-rawler`, \
        that Luxtable downloads on demand ([rawler-helper-1](https://github.com/sbaillar/luxtable/releases/tag/rawler-helper-1)).
        - **Bigger filmstrip pictures.** A size slider in the filmstrip's filter bar, plus ⌃⌘= and ⌃⌘-.
        - **AI Cull says why.** Every AI reject carries a short note
          shown in the info panel.

        ## Install

        macOS 26, Apple silicon. Unzip and move **Luxtable.app** to Applications.
        """

    @Test func notesAreTheWhatsNewBulletsInPlainText() {
        let notes = ReleaseNotes.short(Self.realBody)
        #expect(notes.count == 3)
        #expect(notes[0].hasPrefix("RAW helper. rawler (LGPL-2.1) is no longer built into Luxtable."))
        #expect(notes[0].contains("program, luxtable-rawler, that"))
        #expect(notes[0].contains("on demand (rawler-helper-1)."))
        #expect(notes[1] == "Bigger filmstrip pictures. A size slider in the filmstrip's filter bar, plus ⌃⌘= and ⌃⌘-.")
        #expect(notes[2] == "AI Cull says why. Every AI reject carries a short note shown in the info panel.", "continuation lines join")
        #expect(!notes.joined().contains("Install"))
        // Other spellings of the heading; Windows line ends.
        #expect(ReleaseNotes.short("### What’s New\r\n* One\r\n* Two\r\n") == ["One", "Two"])
        #expect(ReleaseNotes.short("# whats new\n- x") != ["x"], "only “What's new”")
    }

    @Test func notesWithoutTheSectionAreTheFirstTenLines() {
        let body = (1...14).map { "Line \($0)" }.joined(separator: "\n\n")
        #expect(ReleaseNotes.short("# Luxtable\n\n" + body) == ["Luxtable"] + (1...9).map { "Line \($0)" })
        #expect(ReleaseNotes.short("") == [])
        #expect(ReleaseNotes.short("## What's new\n\nJust text.\n") == ["Just text."])
    }

    // MARK: - Checking

    @Test func aManualCheckShowsTheUpdateOrUpToDate() async throws {
        let r = try Self.rig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        #expect(u.isAvailable)
        #expect(u.currentVersion == "0.1.18")
        #expect(u.automatic, "on by default")
        #expect(!u.includeBeta, "off by default")
        #expect(u.lastChecked == nil)
        await u.check(manual: true)
        #expect(u.state == .upToDate, "betas aren't offered unless asked for")
        #expect(u.lastChecked == r.clock.now)
        #expect(UpdateText.title(u.state) == "You’re up to date")
        #expect(UpdateText.detail(u.state, current: "0.1.18", beta: false) == "Luxtable 0.1.18 is the newest version.")
        u.includeBeta = true
        await u.check(manual: true)
        guard case .available(let rel) = u.state else { Issue.record("\(u.state)"); return }
        #expect(rel.version.description == "0.1.19-beta.2")
        #expect(u.notice == nil, "a manual check shows the sheet, not the notice")
        #expect(UpdateText.title(u.state) == "Luxtable 0.1.19-beta.2 is available")
        #expect(UpdateText.available(rel, current: "0.1.18") == "Luxtable 0.1.19-beta.2 is available (you have 0.1.18).")
        // Settings are remembered.
        let again = Updater(host: u.host, defaults: u.defaults, support: r.support, feed: r.feed)
        #expect(again.includeBeta)
        #expect(again.lastChecked == r.clock.now)
    }

    @Test func checkNowOpensTheSheet() async throws {
        let r = try Self.rig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        r.updater.checkNow()
        #expect(r.updater.sheetShown)
        #expect(await waitUntil { r.updater.state == .upToDate })
        r.updater.later()
        #expect(!r.updater.sheetShown)
        #expect(r.updater.state == .idle)
    }

    @Test func aFailedCheckIsSaidOnlyWhenAsked() async throws {
        let r = try Self.rig(feed: nil)
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let offline = Updater(host: r.updater.host, defaults: Self.defaults(), support: r.support, feed: Feed(data: nil))
        await offline.check(manual: false)
        #expect(offline.state == .idle, "an automatic check never interrupts")
        #expect(offline.lastError == "offline")
        #expect(UpdateText.status(offline) == "The last check didn’t work: offline")
        await offline.check(manual: true)
        #expect(offline.state == .failed("Luxtable couldn’t check for updates: offline"))
        #expect(UpdateText.status(offline) == "Luxtable couldn’t check for updates: offline")
        #expect(offline.lastChecked == nil)
    }

    @Test func skippedVersionsStayQuietUntilAskedFor() async throws {
        let r = try Self.rig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        u.includeBeta = true
        await u.check(manual: false)
        #expect(u.notice?.version.description == "0.1.19-beta.2", "an automatic check shows the notice")
        u.showSheet()
        #expect(u.sheetShown)
        #expect(u.notice == nil)
        u.skip()
        #expect(u.skipped == "0.1.19-beta.2")
        #expect(u.state == .idle)
        #expect(!u.sheetShown)
        await u.check(manual: false)
        #expect(u.notice == nil)
        #expect(u.state == .idle)
        await u.check(manual: true)
        guard case .available(let rel) = u.state else { Issue.record("\(u.state)"); return }
        #expect(rel.version.description == "0.1.19-beta.2", "a manual check still shows it")
        // Remembered.
        #expect(Updater(host: u.host, defaults: u.defaults, support: r.support, feed: r.feed).skipped == "0.1.19-beta.2")
        // Later keeps the offer; skip() outside an offer does nothing.
        u.later()
        guard case .available = u.state else { Issue.record("\(u.state)"); return }
        await u.check(manual: false) // the skipped version found again: back to quiet
        #expect(u.state == .idle)
        u.skip()
        #expect(u.state == .idle)
    }

    @Test func automaticChecksRunAtMostDaily() async throws {
        let r = try Self.rig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        #expect(u.isDue, "never checked")
        await u.tick()
        #expect(r.feed.calls.count == 1)
        #expect(!u.isDue)
        r.clock.advance(hours: 23)
        await u.tick()
        #expect(r.feed.calls.count == 1, "not again within a day")
        r.clock.advance(hours: 1)
        #expect(u.isDue)
        await u.tick()
        #expect(r.feed.calls.count == 2)
        r.clock.advance(hours: 48)
        u.automatic = false
        #expect(!u.isDue)
        await u.tick()
        #expect(r.feed.calls.count == 2, "off: never")
        #expect(UpdateText.status(u).hasPrefix("Last checked "))
    }

    @Test func theScheduleChecksAfterLaunchThenHourlyWhenDue() async throws {
        let r = try Self.rig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let sleeps = Counter()
        let clock = r.clock
        r.updater.startAutomaticChecks(sleep: { d in
            sleeps.add()
            if d == Updater.poll { clock.advance(hours: 12) } // each poll: half a day later
            if sleeps.count > 5 { throw CancellationError() }
        })
        r.updater.startAutomaticChecks(sleep: { _ in Issue.record("a second schedule") })
        #expect(await waitUntil { sleeps.count > 5 })
        // Launch, then polls at +12 h (not due), +24 h (due), +36 h (not), +48 h (due).
        #expect(await waitUntil { r.feed.calls.count == 3 })
        r.updater.stopAutomaticChecks()
        // Off: the launch check doesn't run either.
        let off = try Self.rig()
        defer { try? FileManager.default.removeItem(at: off.support.deletingLastPathComponent()) }
        off.updater.automatic = false
        let done = Counter()
        off.updater.startAutomaticChecks(sleep: { _ in done.add(); if done.count > 1 { throw CancellationError() } })
        #expect(await waitUntil { done.count > 1 })
        #expect(off.feed.calls.count == 0)
        // Without an installed app there's nothing to check.
        let none = Updater(host: nil, defaults: Self.defaults(), feed: Feed(data: nil))
        none.startAutomaticChecks(sleep: { _ in Issue.record("scheduled without an app") })
        none.checkNow()
        #expect(!none.sheetShown)
        #expect(!none.isDue)
        #expect(none.launched() == nil)
        #expect(UpdateText.status(none) == "Updates are available only in the installed app.")
    }

    // MARK: - Download and verify

    @Test func aVerifiedDownloadWaitsReadyAndRestartQuits() async throws {
        let r = try await Self.downloadRig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        await u.download(restart: false)
        guard case .ready(let rel) = u.state else { Issue.record("\(u.state)"); return }
        #expect(rel.version.description == "0.1.19")
        let ready = try #require(u.readyApp)
        #expect(FileManager.default.fileExists(atPath: ready.appendingPathComponent("Contents/Info.plist").path))
        // Only the verified app is left: no zip, no staging folder.
        #expect(try FileManager.default.contentsOfDirectory(atPath: r.support.appendingPathComponent("Updates").path) == ["Ready"])
        // The folder the download was unpacked in and the update waits in: this user's only.
        let mode = try FileManager.default.attributesOfItem(atPath: r.support.appendingPathComponent("Updates").path)[.posixPermissions]
        #expect((mode as? NSNumber)?.intValue == 0o700)
        #expect(r.system.terminated == 0, "Download only: nothing quits")
        #expect(UpdateText.status(u) == "Luxtable 0.1.19 installs when you quit.")
        // A check meanwhile keeps the ready update.
        await u.check(manual: false)
        #expect(u.state == .ready(rel))
        u.sheetShown = true // Restart Now is clicked in the update sheet
        u.restart()
        #expect(r.system.terminated == 1)
        #expect(!u.sheetShown, "AppKit refuses to quit while a sheet is open: the sheet closes first")
        #expect(u.relaunchRequested)
        #expect(FileManager.default.fileExists(atPath: r.installed.path), "the running app is never touched")
    }

    @Test func downloadAndRestartQuitsOnceVerified() async throws {
        let r = try await Self.downloadRig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        r.updater.sheetShown = true
        await r.updater.download(restart: true)
        #expect(r.system.terminated == 1)
        #expect(!r.updater.sheetShown, "the sheet closes, or the quit is refused")
        #expect(r.updater.relaunchRequested)
    }

    /// Every failure: a clear message, nothing installed, no staging left.
    @Test(arguments: [
        ("checksum", "The download isn’t the file GitHub published (checksum mismatch). Nothing was installed."),
        ("identifier", "The download isn’t Luxtable (its identifier is “com.example.other”). Nothing was installed."),
        ("version", "The download is version “0.1.20”, not 0.1.19. Nothing was installed."),
        ("signature", "The downloaded app’s signature doesn’t check out: invalid signature"),
        ("signer", "The download isn’t signed the way this copy of Luxtable is. Nothing was installed."),
        ("size", "The download isn’t the expected size. Nothing was installed."),
        ("download", "The update couldn’t be downloaded: HTTP 404 for Luxtable.zip"),
    ])
    func aBadDownloadInstallsNothing(_ c: (String, String)) async throws {
        struct Fails: ModelDownloader {
            func download(_ url: URL, to destination: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
                throw SegmentationError.download("HTTP 404 for Luxtable.zip")
            }
        }
        let zip = try await Self.zipOfApp(version: "0.1.19")
        let r: Rig = switch c.0 {
        case "checksum": try await Self.downloadRig(digest: String(repeating: "0", count: 64))
        case "identifier": try await Self.downloadRig(id: "com.example.other")
        case "version": try await Self.downloadRig(zipVersion: "0.1.20")
        case "signature": try await Self.downloadRig(signature: "The downloaded app’s signature doesn’t check out: invalid signature")
        case "signer": try await Self.downloadRig(releaseSigned: false)
        case "size": try await Self.downloadRig(size: Int64(zip.count) + 10)
        default: try await Self.downloadRig(downloader: Fails())
        }
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        await r.updater.download(restart: true)
        #expect(r.updater.state == .failed(c.1))
        #expect(UpdateText.title(r.updater.state) == "The update didn’t work")
        #expect(r.updater.readyApp == nil)
        let left = (try? FileManager.default.contentsOfDirectory(atPath: r.support.appendingPathComponent("Updates").path)) ?? []
        #expect(left.isEmpty, "\(left)")
        #expect(r.system.terminated == 0)
        // Quitting now installs nothing.
        r.updater.applicationWillTerminate(pid: 1)
        #expect(r.system.spawned.isEmpty)
    }

    @Test func cancellingADownloadKeepsTheOffer() async throws {
        let r = try await Self.downloadRig(downloader: Stalls())
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        let run = Task { await u.download(restart: true) }
        #expect(await waitUntil { if case .downloading = u.state { return true }; return false })
        #expect(u.isBusy)
        #expect(UpdateText.status(u).hasPrefix("Downloading Luxtable 0.1.19… "))
        #expect(UpdateText.title(u.state) == "Downloading Luxtable 0.1.19…")
        u.checkNow() // shows the download, starts nothing
        u.cancelDownload()
        await run.value
        guard case .available = u.state else { Issue.record("\(u.state)"); return }
        #expect(r.system.terminated == 0)
        #expect(((try? FileManager.default.contentsOfDirectory(atPath: r.support.appendingPathComponent("Updates").path)) ?? []).isEmpty)
    }

    // MARK: - Install and resume

    @Test func quittingWithAReadyUpdateStartsTheRelauncherAndKeepsThePlace() async throws {
        let r = try await Self.downloadRig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        var place = ResumeState()
        place.sessionPath = "/photos/2026-10-01 Hike"
        place.focusedName = "DSC01234.ARW"
        u.resumeState = { v, n in
            var p = place
            p.updatedTo = v
            p.notes = n
            return p
        }
        await u.download(restart: false)
        // Restart, then the quit is cancelled: nothing spawned, still ready.
        u.restart()
        u.quitCancelled()
        #expect(!u.relaunchRequested)
        #expect(r.system.spawned.isEmpty)
        guard case .ready = u.state else { Issue.record("\(u.state)"); return }
        // A plain quit later installs it, without reopening.
        u.applicationWillTerminate(pid: 4242)
        let (script, args) = try #require(r.system.spawned.first)
        #expect(script == UpdateTools.relauncher)
        // With what the update must still be when it is installed: the signer and the version.
        #expect(args == ["4242", r.installed.path, u.readyApp!.path,
                         r.support.appendingPathComponent("Previous Version/Luxtable.app").path, "0", "/usr/bin/open",
                         ReleaseSigners.requirement(identifier: "app.test.luxtable", signers: ReleaseSigners.accepted), "0.1.19"])
        let saved = try #require(ResumeStore(url: r.support.appendingPathComponent("resume.json")).consume())
        #expect(saved.focusedName == "DSC01234.ARW")
        #expect(saved.updatedTo == "0.1.19")
        #expect(saved.notes == ["New things."])
    }

    @Test func restartAsksToReopen() async throws {
        let r = try await Self.downloadRig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        await r.updater.download(restart: true)
        r.updater.applicationWillTerminate(pid: 7)
        #expect(r.system.spawned.first?.1[4] == "1")
    }

    @Test func aFolderLuxtableCantWriteGetsTheAppShownInFinder() async throws {
        let r = try await Self.downloadRig()
        let apps = r.installed.deletingLastPathComponent()
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: apps.path)
            try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent())
        }
        await r.updater.download(restart: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: apps.path)
        r.updater.restart()
        guard case .manualInstall(_, let app) = r.updater.state else { Issue.record("\(r.updater.state)"); return }
        #expect(r.system.revealed == [app])
        #expect(r.system.terminated == 0)
        #expect(UpdateText.title(r.updater.state) == "Install Luxtable 0.1.19 by hand")
        #expect(UpdateText.detail(r.updater.state, current: "0.1.18", beta: false).contains("drag it to your Applications folder"))
        r.updater.applicationWillTerminate(pid: 1)
        #expect(r.system.spawned.isEmpty, "never a relauncher that can't move the app")
    }

    @Test func aRelauncherThatCantStartLeavesNoResume() async throws {
        let r = try await Self.downloadRig()
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        var tools = r.system.tools()
        tools.spawn = { _, _ in throw UpdateError("no shell") }
        let u = Updater(host: r.updater.host, defaults: Self.defaults(), support: r.support,
                        feed: r.updater.feed, downloader: r.updater.downloader, tools: tools)
        await u.check(manual: true)
        await u.download(restart: false)
        u.applicationWillTerminate(pid: 1)
        #expect(!FileManager.default.fileExists(atPath: r.support.appendingPathComponent("resume.json").path))
    }

    @Test func theNextLaunchSaysWhatsNewOnceAndClearsDownloads() throws {
        let r = try Self.rig(current: "0.1.19")
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let store = ResumeStore(url: r.support.appendingPathComponent("resume.json"))
        var state = ResumeState()
        state.updatedTo = "0.1.19"
        state.notes = ["One", "Two"]
        try store.save(state)
        let leftover = r.support.appendingPathComponent("Updates/.staging-x")
        try FileManager.default.createDirectory(at: leftover, withIntermediateDirectories: true)
        #expect(r.updater.launched() == state)
        #expect(r.updater.whatsNew == Updater.WhatsNew(version: "0.1.19", reason: .updated,
                                                       notes: .loaded([VersionNotes(version: AppVersion("0.1.19")!, notes: ["One", "Two"])])))
        #expect(r.updater.whatsNew?.id == "updated-0.1.19")
        #expect(!FileManager.default.fileExists(atPath: leftover.path))
        r.updater.whatsNew = nil
        #expect(r.updater.launched() == nil, "once")
        #expect(r.updater.whatsNew == nil)
        // The install didn't happen (the old version came back): the place, but no "Updated to".
        try store.save(state)
        let old = try Self.rig(current: "0.1.18")
        defer { try? FileManager.default.removeItem(at: old.support.deletingLastPathComponent()) }
        let u = Updater(host: old.updater.host, defaults: Self.defaults(), support: r.support, feed: old.feed)
        #expect(u.launched()?.notes == ["One", "Two"])
        #expect(u.whatsNew == nil)
    }

    // MARK: - What's new across versions

    /// Releases 0.3.0 … 0.5.0-beta.1: 0.3.1 has no notes, two betas, each release's one bullet
    /// names it ("Notes 0.4.2").
    static func historyJSON() throws -> Data {
        let tags: [(String, Bool, String)] = [
            ("v0.5.0-beta.1", true, "## What's new\n\n- Notes 0.5.0-beta.1\n"),
            ("v0.4.2", false, "## What's new\n\n- Notes 0.4.2\n- More 0.4.2\n"),
            ("v0.4.1", false, "## What's new\n\n- Notes 0.4.1\n"),
            ("v0.4.0", false, "## What's new\n\n- Notes 0.4.0\n"),
            ("v0.4.0-beta.1", true, "## What's new\n\n- Notes 0.4.0-beta.1\n"),
            ("v0.3.1", false, ""),
            ("v0.3.0", false, "## What's new\n\n- Notes 0.3.0\n"),
        ]
        return try JSONSerialization.data(withJSONObject: tags.map { tag, pre, body -> [String: Any] in
            let name = "Luxtable-\(tag.dropFirst())-macos-arm64.zip"
            return ["tag_name": tag, "prerelease": pre, "draft": false, "body": body,
                    "assets": [["name": name, "size": 1000, "digest": "sha256:\(String(repeating: "a", count: 64))",
                                "browser_download_url": "https://github.com/sbaillar/luxtable/releases/download/\(tag)/\(name)"]]]
        })
    }

    static func versions(_ groups: [VersionNotes]) -> [String] { groups.map(\.version.description) }

    @Test func changesAreEverySkippedReleaseNewestFirstOnTheChannel() throws {
        let all = try ReleaseFeed.releases(from: Self.historyJSON())
        let v = { AppVersion($0)! }
        let stable = ReleaseFeed.changes(all, after: v("0.3.0"), upTo: v("0.4.2"), beta: false)
        #expect(Self.versions(stable) == ["0.4.2", "0.4.1", "0.4.0"], "no betas, and 0.3.1 has no notes")
        #expect(stable.first?.notes == ["Notes 0.4.2", "More 0.4.2"])
        #expect(stable.first?.id == "0.4.2")
        #expect(Self.versions(ReleaseFeed.changes(all, after: v("0.3.0"), upTo: v("0.4.2"), beta: true))
                == ["0.4.2", "0.4.1", "0.4.0", "0.4.0-beta.1"])
        #expect(Self.versions(ReleaseFeed.changes(all, after: v("0.4.1"), upTo: v("0.4.2"), beta: false)) == ["0.4.2"])
        #expect(ReleaseFeed.changes(all, after: v("0.4.2"), upTo: v("0.4.2"), beta: false).isEmpty)
        #expect(ReleaseFeed.changes(all, after: v("0.3.0"), upTo: v("0.3.1"), beta: false).isEmpty, "a release with no notes")
        // The version itself counts on the stable channel (a beta installed by hand).
        #expect(Self.versions(ReleaseFeed.changes(all, after: v("0.4.2"), upTo: v("0.5.0-beta.1"), beta: false)) == ["0.5.0-beta.1"])
        // A beta tester moving on to the release: the beta's notes were already seen.
        #expect(Self.versions(ReleaseFeed.changes(all, after: v("0.4.0-beta.1"), upTo: v("0.4.2"), beta: true))
                == ["0.4.2", "0.4.1", "0.4.0"])
    }

    @Test func recentIsTheRunningVersionAndTheFewBeforeIt() throws {
        let all = try ReleaseFeed.releases(from: Self.historyJSON())
        let v = { AppVersion($0)! }
        #expect(Self.versions(ReleaseFeed.recent(all, upTo: v("0.4.2"), count: 5, beta: false)) == ["0.4.2", "0.4.1", "0.4.0", "0.3.0"],
                "nothing newer, no betas, nothing without notes")
        #expect(Self.versions(ReleaseFeed.recent(all, upTo: v("0.4.2"), count: 2, beta: false)) == ["0.4.2", "0.4.1"])
        #expect(Self.versions(ReleaseFeed.recent(all, upTo: v("0.4.2"), count: 5, beta: true))
                == ["0.4.2", "0.4.1", "0.4.0", "0.4.0-beta.1", "0.3.0"])
        #expect(Self.versions(ReleaseFeed.recent(all, upTo: v("0.5.0-beta.1"), count: 2, beta: false)) == ["0.5.0-beta.1", "0.4.2"])
        #expect(ReleaseFeed.recent(all, upTo: v("0.2.0"), count: 5, beta: false).isEmpty)
    }

    @Test func theUpdateSheetListsEveryVersionSinceTheRunningOne() async throws {
        let r = try Self.rig(current: "0.3.0", feed: try Self.historyJSON())
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        #expect(u.changes.isEmpty)
        await u.check(manual: true)
        #expect(u.state.offered == "0.4.2")
        #expect(Self.versions(u.changes) == ["0.4.2", "0.4.1", "0.4.0"])
        u.includeBeta = true
        await u.check(manual: true)
        #expect(u.state.offered == "0.5.0-beta.1")
        #expect(Self.versions(u.changes) == ["0.5.0-beta.1", "0.4.2", "0.4.1", "0.4.0", "0.4.0-beta.1"])
    }

    /// A launch of `current` after `remembered` ran (nil: never), with an in-app update's
    /// `saved` notes (nil: none). Waits for the notes' fetch.
    static func launch(current: String = "0.4.2", remembered: String?, automatic: Bool = true, saved: [String]? = nil,
                       feed data: Data?) async throws -> (Updater, Feed, UserDefaults) {
        let support = temp("launch")
        defer { try? FileManager.default.removeItem(at: support) }
        let d = defaults()
        d.set(remembered, forKey: Updater.Keys.lastVersion)
        d.set(automatic, forKey: Updater.Keys.automatic)
        if let saved {
            var state = ResumeState()
            state.updatedTo = current
            state.notes = saved
            try ResumeStore(url: support.appendingPathComponent("resume.json")).save(state)
        }
        let feed = Feed(data: data)
        let u = Updater(host: .init(bundle: support.appendingPathComponent("Luxtable.app"), identifier: "app.test.luxtable",
                                    version: AppVersion(current)!),
                        defaults: d, support: support, feed: feed)
        _ = u.launched()
        await u.notesTask?.value
        return (u, feed, d)
    }

    static func shown(_ u: Updater) -> [String]? {
        guard let w = u.whatsNew else { return nil }
        #expect(w.reason == .updated)
        #expect(w.version == u.currentVersion)
        guard case .loaded(let g) = w.notes else { Issue.record("\(w.notes)"); return nil }
        return g.map { "\($0.version): \($0.notes.joined(separator: " "))" }
    }

    @Test func theLaunchAfterAnUpdateShowsEveryReleaseSinceTheLastRun() async throws {
        let feed = try Self.historyJSON()
        // Updated outside the app (a disk image, Homebrew): the feed says what changed.
        let (u, f, d) = try await Self.launch(remembered: "0.3.0", feed: feed)
        #expect(Self.shown(u) == ["0.4.2: Notes 0.4.2 More 0.4.2", "0.4.1: Notes 0.4.1", "0.4.0: Notes 0.4.0"])
        #expect(f.calls.count == 1)
        #expect(d.string(forKey: Updater.Keys.lastVersion) == "0.4.2", "remembered for next time")
        // In the app: the feed still wins over the newest release's saved notes.
        let (inApp, _, _) = try await Self.launch(remembered: "0.4.0", saved: ["Saved"], feed: feed)
        #expect(Self.shown(inApp) == ["0.4.2: Notes 0.4.2 More 0.4.2", "0.4.1: Notes 0.4.1"])
        // Once: the next launch of the same version says nothing and fetches nothing.
        let (again, f2, _) = try await Self.launch(remembered: "0.4.2", feed: feed)
        #expect(again.whatsNew == nil)
        #expect(f2.calls.count == 0)
        // An older version back (the previous one dragged over): nothing.
        let (older, _, _) = try await Self.launch(current: "0.4.1", remembered: "0.4.2", feed: feed)
        #expect(older.whatsNew == nil)
    }

    @Test func theFirstRunEverShowsNothing() async throws {
        let (u, f, d) = try await Self.launch(remembered: nil, feed: try Self.historyJSON())
        #expect(u.whatsNew == nil, "new users get the Getting Started tour instead")
        #expect(f.calls.count == 0)
        #expect(d.string(forKey: Updater.Keys.lastVersion) == "0.4.2")
        // Updated in the app from a version before the remembered version: the saved notes.
        let (old, f2, _) = try await Self.launch(remembered: nil, saved: ["Saved"], feed: try Self.historyJSON())
        #expect(Self.shown(old) == ["0.4.2: Saved"])
        #expect(f2.calls.count == 0)
    }

    @Test func withoutAutomaticChecksOrTheFeedTheSavedNotesStand() async throws {
        let feed = try Self.historyJSON()
        let (off, f, _) = try await Self.launch(remembered: "0.3.0", automatic: false, saved: ["Saved"], feed: feed)
        #expect(Self.shown(off) == ["0.4.2: Saved"])
        #expect(f.calls.count == 0, "no request at launch with automatic checks off")
        let (offOutside, f2, _) = try await Self.launch(remembered: "0.3.0", automatic: false, feed: feed)
        #expect(offOutside.whatsNew == nil)
        #expect(f2.calls.count == 0)
        let (offline, f3, _) = try await Self.launch(remembered: "0.3.0", saved: ["Saved"], feed: nil)
        #expect(Self.shown(offline) == ["0.4.2: Saved"])
        #expect(f3.calls.count == 1)
        let (offlineOutside, _, _) = try await Self.launch(remembered: "0.3.0", feed: nil)
        #expect(offlineOutside.whatsNew == nil)
        // An in-app update whose release has no notes: still "Updated to", with nothing listed.
        let (empty, _, _) = try await Self.launch(current: "0.3.1", remembered: "0.3.0", saved: [], feed: feed)
        #expect(Self.shown(empty) == ["0.3.1: "])
    }

    @Test func helpWhatsNewFetchesTheRecentReleases() async throws {
        let r = try Self.rig(current: "0.4.2", feed: try Self.historyJSON())
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = r.updater
        u.automatic = false // a user action: it fetches anyway
        u.showWhatsNew()
        #expect(u.whatsNew == Updater.WhatsNew(version: "0.4.2", reason: .help, notes: .loading))
        #expect(u.whatsNew?.id == "help-0.4.2")
        await u.notesTask?.value
        guard case .loaded(let g) = u.whatsNew?.notes else { Issue.record("\(String(describing: u.whatsNew))"); return }
        #expect(Self.versions(g) == ["0.4.2", "0.4.1", "0.4.0", "0.3.0"])
        #expect(r.feed.calls.count == 1)
        u.includeBeta = true
        u.showWhatsNew()
        await u.notesTask?.value
        guard case .loaded(let b) = u.whatsNew?.notes else { Issue.record("\(String(describing: u.whatsNew))"); return }
        #expect(Self.versions(b) == ["0.4.2", "0.4.1", "0.4.0", "0.4.0-beta.1", "0.3.0"])
        // Closed before the notes arrived: it stays closed.
        u.showWhatsNew()
        u.whatsNew = nil
        await u.notesTask?.value
        #expect(u.whatsNew == nil)
    }

    @Test func helpWhatsNewSaysWhenTheNotesCantBeFetched() async throws {
        let r = try Self.rig(current: "0.4.2", feed: try Self.historyJSON())
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        let u = Updater(host: r.updater.host, defaults: Self.defaults(), support: r.support, feed: Feed(data: nil))
        u.showWhatsNew()
        await u.notesTask?.value
        #expect(u.whatsNew?.notes == .failed("Luxtable couldn’t get the release notes: offline"))
        let none = Updater(host: nil, defaults: Self.defaults(), support: r.support, feed: Feed(data: nil))
        none.showWhatsNew()
        #expect(none.whatsNew == nil, "only where the updater is available")
        #expect(ReleaseFeed.page.absoluteString == "https://github.com/sbaillar/luxtable/releases")
    }

    // MARK: - The relauncher, for real

    /// What an ad-hoc signed fake app satisfies (`adHocSign`): the relauncher tests' stand-in
    /// for `ReleaseSigners.requirement`.
    static let fakeRequirement = "identifier \"app.test.luxtable\""

    /// Runs the relauncher like the app does, against temp folders; returns its exit status
    /// and what the opener was asked to open. Its `PATH` has only programs that must not run.
    static func runRelauncher(old: URL, new: URL, backup: URL, relaunch: Bool, in dir: URL,
                              requirement: String = fakeRequirement, version: String = "0.1.19") async throws -> (Int32, String) {
        let planted = dir.appendingPathComponent("planted")
        try FileManager.default.createDirectory(at: planted, withIntermediateDirectories: true)
        for tool in ["mv", "rm", "mkdir", "sleep", "dirname", "basename", "codesign", "plutil"] {
            let t = planted.appendingPathComponent(tool)
            try Data("#!/bin/sh\n: > \"$0.ran\"\nexit 1\n".utf8).write(to: t)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: t.path)
        }
        let log = dir.appendingPathComponent("opened.log")
        let opener = dir.appendingPathComponent("opener")
        // Logs next to itself (the folder's name has quotes and a `$` in it).
        try Data("#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$(dirname \"$0\")/opened.log\"\n".utf8).write(to: opener)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: opener.path)
        let sleeper = Process() // stands in for the quitting app
        sleeper.executableURL = URL(fileURLWithPath: "/bin/sleep")
        sleeper.arguments = ["0.3"]
        try sleeper.run()
        let (status, _) = try await UpdateTools.run("/usr/bin/env", ["PATH=\(planted.path)", "/bin/sh", "-c", UpdateTools.relauncher,
                                                                     "luxtable-update", String(sleeper.processIdentifier), old.path,
                                                                     new.path, backup.path, relaunch ? "1" : "0", opener.path,
                                                                     requirement, version])
        #expect(!sleeper.isRunning, "it waited for the app to exit")
        let ran = try FileManager.default.contentsOfDirectory(atPath: planted.path).filter { $0.hasSuffix(".ran") }
        #expect(ran.isEmpty, "only the system's tools, whatever PATH says: \(ran)")
        try FileManager.default.removeItem(at: planted)
        return (status, (try? String(contentsOf: log, encoding: .utf8)) ?? "")
    }

    static func marker(_ app: URL) -> String? {
        (try? String(contentsOf: app.appendingPathComponent("Contents/MacOS/Luxtable"), encoding: .utf8))?
            .split(separator: "\n").dropFirst().first.map(String.init)
    }

    @Test func theRelauncherSwapsTheAppAndKeepsOneBackup() async throws {
        let dir = Self.temp("swap with spaces 'and' \"quotes\" $HOME")
        defer { try? FileManager.default.removeItem(at: dir) }
        let old = try Self.fakeApp(at: dir.appendingPathComponent("My Apps/Luxtable.app"), version: "0.1.18", marker: "old")
        let new = try Self.fakeApp(at: dir.appendingPathComponent("Support/Updates/Ready/Luxtable.app"), version: "0.1.19", marker: "new")
        try await Self.adHocSign(new)
        let backup = dir.appendingPathComponent("Support/Previous Version/Luxtable.app")
        try Self.fakeApp(at: backup, version: "0.1.17", marker: "older")
        let (status, opened) = try await Self.runRelauncher(old: old, new: new, backup: backup, relaunch: true, in: dir)
        #expect(status == 0)
        #expect(Self.marker(old) == "# new", "the new app is at the old one's exact path")
        #expect(Self.marker(backup) == "# old", "the replaced app is the one backup (the older one is gone)")
        #expect(!FileManager.default.fileExists(atPath: new.path))
        #expect(opened == old.path + "\n")
        let left = try FileManager.default.contentsOfDirectory(atPath: old.deletingLastPathComponent().path)
        #expect(left == ["Luxtable.app"], "no staged or set-aside copy is left next to the app")
    }

    /// The old app is never deleted before the new one is in place: if it can't go to the
    /// backup folder, it stays next to the new one.
    @Test func theRelauncherKeepsTheOldAppWhenTheBackupCantBeWritten() async throws {
        let dir = Self.temp("backup refused")
        let locked = dir.appendingPathComponent("Locked")
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path)
            try? FileManager.default.removeItem(at: dir)
        }
        let old = try Self.fakeApp(at: dir.appendingPathComponent("Applications/Luxtable.app"), version: "0.1.18", marker: "old")
        let new = try Self.fakeApp(at: dir.appendingPathComponent("Ready/Luxtable.app"), version: "0.1.19", marker: "new")
        try await Self.adHocSign(new)
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: locked.path)
        let backup = locked.appendingPathComponent("Previous Version/Luxtable.app")
        let (status, _) = try await Self.runRelauncher(old: old, new: new, backup: backup, relaunch: false, in: dir)
        #expect(status == 0)
        #expect(Self.marker(old) == "# new")
        let apps = old.deletingLastPathComponent()
        let aside = try FileManager.default.contentsOfDirectory(atPath: apps.path).filter { $0.hasPrefix(".Luxtable.app.previous-") }
        #expect(aside.count == 1)
        #expect(Self.marker(apps.appendingPathComponent(aside.first ?? "")) == "# old", "kept, hidden next to the new one")
    }

    @Test func theRelauncherPutsTheOldAppBackWhenTheMoveFails() async throws {
        let dir = Self.temp("rollback")
        let ready = dir.appendingPathComponent("Ready")
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ready.path)
            try? FileManager.default.removeItem(at: dir)
        }
        let old = try Self.fakeApp(at: dir.appendingPathComponent("Applications/Luxtable.app"), version: "0.1.18", marker: "old")
        let new = try Self.fakeApp(at: ready.appendingPathComponent("Luxtable.app"), version: "0.1.19", marker: "new")
        let backup = dir.appendingPathComponent("Previous Version/Luxtable.app")
        // The new app can't be moved out of its folder.
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: ready.path)
        let (status, opened) = try await Self.runRelauncher(old: old, new: new, backup: backup, relaunch: true, in: dir)
        #expect(status == 6)
        #expect(Self.marker(old) == "# old", "the old app is back where it was")
        #expect(!FileManager.default.fileExists(atPath: backup.path))
        #expect(opened == old.path + "\n", "and reopened")
        // A missing new app: nothing moves; no reopen after a plain quit.
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ready.path)
        let (gone, none) = try await Self.runRelauncher(old: old, new: dir.appendingPathComponent("nope.app"), backup: backup,
                                                        relaunch: false, in: dir)
        #expect(gone == 4)
        #expect(none == old.path + "\n", "the log is unchanged: not reopened")
        #expect(Self.marker(old) == "# old")
    }

    /// The update waited in the support folder since it was verified, perhaps for days. What
    /// is there when the app quits is checked again, and only that update is installed: not a
    /// changed one, not an older release put in its place, not one by another signer.
    @Test(arguments: ["changed", "unsigned", "older", "signer"])
    func theRelauncherInstallsOnlyTheUpdateThatWasVerified(_ c: String) async throws {
        let dir = Self.temp("recheck")
        defer { try? FileManager.default.removeItem(at: dir) }
        let old = try Self.fakeApp(at: dir.appendingPathComponent("Applications/Luxtable.app"), version: "0.1.18", marker: "old")
        let new = try Self.fakeApp(at: dir.appendingPathComponent("Ready/Luxtable.app"), version: c == "older" ? "0.1.17" : "0.1.19",
                                   marker: "new")
        if c != "unsigned" { try await Self.adHocSign(new) }
        if c == "changed" {
            try Data("#!/bin/sh\n# swapped\nexit 0\n".utf8).write(to: new.appendingPathComponent("Contents/MacOS/Luxtable"))
        }
        let backup = dir.appendingPathComponent("Previous Version/Luxtable.app")
        // "signer": validly signed, but not by a release signer.
        let requirement = c == "signer" ? ReleaseSigners.requirement(identifier: "app.test.luxtable", signers: ReleaseSigners.accepted)
            : Self.fakeRequirement
        let (status, opened) = try await Self.runRelauncher(old: old, new: new, backup: backup, relaunch: true, in: dir,
                                                            requirement: requirement)
        #expect(status == 7)
        #expect(Self.marker(old) == "# old", "the installed app is untouched")
        #expect(!FileManager.default.fileExists(atPath: backup.path))
        #expect(opened == old.path + "\n", "and reopened")
        #expect(try FileManager.default.contentsOfDirectory(atPath: old.deletingLastPathComponent().path) == ["Luxtable.app"],
                "the refused copy isn't left next to the app")
    }

    @Test func theRelauncherRefusesEmptyOrOddArguments() async throws {
        let rest = ["0", "/usr/bin/true", Self.fakeRequirement, "1.0.0"]
        for args in [["1", "", "/b.app", "/c.app"] + rest, ["1", "/a.app", "/b.app", ""] + rest, ["1", "/a.app", "/b.app", "/"] + rest,
                     // Without what to check the update against, nothing is installed.
                     ["1", "/a.app", "/b.app", "/c.app", "0", "/usr/bin/true"],
                     ["1", "/a.app", "/b.app", "/c.app", "0", "/usr/bin/true", "", "1.0.0"],
                     ["1", "/a.app", "/b.app", "/c.app", "0", "/usr/bin/true", Self.fakeRequirement, ""]] {
            let (status, _) = try await UpdateTools.run("/bin/sh", ["-c", UpdateTools.relauncher, "luxtable-update"] + args)
            #expect(status == 2, "\(args)")
        }
        // Every path variable is used quoted.
        let s = UpdateTools.relauncher
        for v in ["old", "new", "backup", "pid", "opener", "relaunch", "req", "version"] {
            let uses = s.components(separatedBy: "$\(v)").count - 1
            let quoted = s.components(separatedBy: "\"$\(v)\"").count - 1
            #expect(uses == quoted, "$\(v) unquoted")
        }
        #expect(!s.contains("rm -rf \"$old\"") && !s.contains("rm -rf \"$new\""))
    }

    // MARK: - System tools

    @Test func theLiveToolsUnpackAndCheckSignatures() async throws {
        let dir = Self.temp("tools")
        defer { try? FileManager.default.removeItem(at: dir) }
        let zip = dir.appendingPathComponent("a.zip")
        try await Self.zipOfApp(version: "1.0.0").write(to: zip)
        try await UpdateTools.live.unzip(zip, dir.appendingPathComponent("out"))
        let app = dir.appendingPathComponent("out/Luxtable.app")
        #expect(FileManager.default.fileExists(atPath: app.appendingPathComponent("Contents/Info.plist").path))
        await #expect(throws: UpdateError.self) { try await UpdateTools.live.unzip(app, dir.appendingPathComponent("bad")) }
        // Unsigned: refused. Ad-hoc signed (as releases are): accepted. Changed after signing: refused.
        await #expect(throws: UpdateError.self) { try await UpdateTools.live.verifySignature(app) }
        let (signed, _) = try await UpdateTools.run("/usr/bin/codesign", ["--force", "--sign", "-", app.path])
        #expect(signed == 0)
        try await UpdateTools.live.verifySignature(app)
        // Who signed it is a code requirement: this one says no more than which app it is.
        #expect(try await UpdateTools.live.satisfies(app, Self.fakeRequirement))
        #expect(try await !UpdateTools.live.satisfies(app, "identifier \"com.example.other\""))
        #expect(try await !UpdateTools.live.satisfies(app, "not a requirement"))
        try Data("#!/bin/sh\nexit 1\n".utf8).write(to: app.appendingPathComponent("Contents/MacOS/Luxtable"))
        await #expect(throws: UpdateError.self) { try await UpdateTools.live.verifySignature(app) }
        #expect(try await !UpdateTools.live.satisfies(app, Self.fakeRequirement), "a changed app satisfies nothing")
        // The relauncher's launcher: /bin/sh -c with the paths as arguments, not waited for.
        let mark = dir.appendingPathComponent("spawned it")
        try UpdateTools.live.spawn("printf '%s' \"$2\" > \"$1\"", [mark.path, "a b"])
        #expect(await waitUntil { (try? String(contentsOf: mark, encoding: .utf8)) == "a b" })
        // A zip with two apps, or none: not Luxtable.
        let two = dir.appendingPathComponent("two")
        try Self.fakeApp(at: two.appendingPathComponent("unpacked/A.app"), version: "1.0.0")
        try Self.fakeApp(at: two.appendingPathComponent("unpacked/B.app"), version: "1.0.0")
        let z = two.appendingPathComponent("z.zip")
        try Data(count: 4).write(to: z)
        var tools = UpdateTools.live
        tools.unzip = { _, _ in }
        let rel = UpdateRelease(version: AppVersion("1.0.0")!, isPrerelease: false, notes: [], page: nil,
                                asset: .init(name: "z.zip", url: URL(string: "https://x.invalid/z.zip")!, size: 4, sha256: ""))
        await #expect(throws: UpdateError("The download doesn’t contain Luxtable.")) {
            try await Updater.verify(zip: z, in: two, release: rel, identifier: "app.test.luxtable",
                                     requirement: Self.fakeRequirement, tools: tools)
        }
    }

    // MARK: - Who signed it

    static let repo = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../..").standardizedFileURL
    static let signerScript = repo.appendingPathComponent("scripts/release-signer.sh").path

    /// Installed copies accept updates only from the signers they were built with. This pins
    /// the pin: `ReleaseSigners.current` changes only by the rotation in docs/RELEASING.md
    /// (the new signer ships as `next` first), or every copy in use stops updating.
    @Test func theReleaseSignerIsTheOneInstalledCopiesWereBuiltWith() throws {
        let cert = UpdateSigner.certificate(sha1: "3c35503f1b6808598f63c7213ad928cdb8101640",
                                            sha256: "a512eba88e762e5532b0f8a3a2421b01167ef5b1131b56d704c2ce06b3ae536b")
        #expect(ReleaseSigners.current == cert)
        #expect(ReleaseSigners.next == nil)
        #expect(ReleaseSigners.accepted == [cert])
        let own = "identifier \"app.luxtable.Luxtable\" and ((certificate leaf = H\"3c35503f1b6808598f63c7213ad928cdb8101640\"))"
        #expect(ReleaseSigners.requirement(identifier: "app.luxtable.Luxtable", signers: ReleaseSigners.accepted) == own)
        // A Developer ID is Apple's anchor and marker fields with the team, not the team alone;
        // a next signer is accepted beside the current one.
        let team = UpdateSigner.developerID(team: "ABCDE12345")
        #expect(team.requirement == "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists"
            + " and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"ABCDE12345\"")
        #expect(ReleaseSigners.requirement(identifier: "a.b", signers: [cert, team])
                == "identifier \"a.b\" and ((\(cert.requirement)) or (\(team.requirement)))")
        // scripts/release.sh checks a build against the same text, read from the same file.
        #expect(try Self.output(Self.signerScript, ["requirement", "app.luxtable.Luxtable"]).1 == own + "\n")
        let dir = Self.temp("pins")
        defer { try? FileManager.default.removeItem(at: dir) }
        let other = dir.appendingPathComponent("Signers.swift")
        try Data("enum ReleaseSigners {\n    public static let current = UpdateSigner.developerID(team: \"ABCDE12345\")\n}\n".utf8).write(to: other)
        #expect(try Self.output(Self.signerScript, ["-f", other.path, "requirement", "a.b"]).1
                == ReleaseSigners.requirement(identifier: "a.b", signers: [team]) + "\n")
        // A file it can't read a signer from, and a signer the keychain has no identity for: errors.
        try Data("enum ReleaseSigners {}\n".utf8).write(to: other)
        #expect(try Self.output(Self.signerScript, ["-f", other.path, "requirement", "a.b"]).0 == 1)
        try Data("static let current = UpdateSigner.certificate(sha1: \"\(String(repeating: "0", count: 40))\", sha256: \"\(String(repeating: "0", count: 64))\")\n".utf8)
            .write(to: other)
        #expect(try Self.output(Self.signerScript, ["-f", other.path, "identity"]).0 == 1)
        #expect(try Self.output(Self.signerScript, ["nonsense"]).0 == 2)
    }

    @Test func theSignerCheckDecidesWhetherADownloadIsInstalled() async throws {
        let dir = Self.temp("signers")
        defer { try? FileManager.default.removeItem(at: dir) }
        let zip = dir.appendingPathComponent("u.zip")
        try await Self.zipOfApp(version: "1.0.0").write(to: zip)
        let size = Int64(try Data(contentsOf: zip).count)
        let rel = UpdateRelease(version: AppVersion("1.0.0")!, isPrerelease: false, notes: [], page: nil,
                                asset: .init(name: "u.zip", url: URL(string: "https://github.com/x/u.zip")!, size: size, sha256: ""))
        let asked = Counter()
        var tools = System().tools()
        tools.satisfies = { app, requirement in
            asked.add()
            #expect(app.lastPathComponent == "Luxtable.app" && requirement == "the requirement")
            return false
        }
        await #expect(throws: UpdateError("The download isn’t signed the way this copy of Luxtable is. Nothing was installed.")) {
            try await Updater.verify(zip: zip, in: dir.appendingPathComponent("s1"), release: rel,
                                     identifier: "app.test.luxtable", requirement: "the requirement", tools: tools)
        }
        #expect(asked.count == 1)
        tools.satisfies = { _, _ in true }
        let app = try await Updater.verify(zip: zip, in: dir.appendingPathComponent("s2"), release: rel,
                                           identifier: "app.test.luxtable", requirement: "the requirement", tools: tools)
        #expect(app.lastPathComponent == "Luxtable.app")
        // The signature comes first: an app whose signature is bad isn't even asked who it is.
        tools = System().tools(signature: "bad signature")
        tools.satisfies = { _, _ in Issue.record("asked about an app with a bad signature"); return true }
        await #expect(throws: UpdateError("bad signature")) {
            try await Updater.verify(zip: zip, in: dir.appendingPathComponent("s3"), release: rel,
                                     identifier: "com.example.other", requirement: "the requirement", tools: tools)
        }
    }

    /// Real signatures, by throwaway certificates nothing trusts (as Luxtable's own is on a
    /// user's Mac): only the pinned certificate passes, and a certificate that merely claims
    /// a Developer ID team doesn't pass for that team.
    @Test func onlyAPinnedSignerSatisfiesTheRequirement() async throws {
        let dir = Self.temp("real signers")
        defer { try? FileManager.default.removeItem(at: dir) }
        let searchList = try Self.output("/usr/bin/security", ["list-keychains", "-d", "user"]).1
        let ours = try await Identity.make(in: Self.temp("id-a", under: dir))
        let theirs = try await Identity.make(in: Self.temp("id-b", under: dir), name: "Someone Else")
        #expect(try Self.output("/usr/bin/security", ["list-keychains", "-d", "user"]).1 == searchList, "the user's keychains are untouched")
        let live = UpdateTools.live
        let requirement = { (signers: [UpdateSigner]) in ReleaseSigners.requirement(identifier: "app.test.luxtable", signers: signers) }
        let app = try Self.fakeApp(at: dir.appendingPathComponent("Luxtable.app"), version: "1.0.0", binary: true)

        try await ours.sign(app)
        try await live.verifySignature(app) // valid though nothing trusts the certificate
        #expect(try await live.satisfies(app, requirement([ours.signer])))
        #expect(try await live.satisfies(app, requirement([theirs.signer, ours.signer])), "a next signer beside the current one")
        #expect(try await !live.satisfies(app, requirement([theirs.signer])))
        #expect(try await !live.satisfies(app, requirement(ReleaseSigners.accepted)))
        #expect(try await !live.satisfies(app, requirement([])), "no signers: nothing passes")
        #expect(try await !live.satisfies(app, ReleaseSigners.requirement(identifier: "com.example.other", signers: [ours.signer])),
                "another app signed by the same certificate")

        // The same certificate with a team claimed: valid, the signature says that team, and
        // it passes for neither that Developer ID team nor another.
        try await ours.sign(app, team: "ABCDE12345")
        try await live.verifySignature(app)
        #expect(try await UpdateTools.run("/usr/bin/codesign", ["-dvv", app.path]).1.contains("TeamIdentifier=ABCDE12345"))
        #expect(try await !live.satisfies(app, requirement([.developerID(team: "ABCDE12345")])))
        #expect(try await live.satisfies(app, requirement([ours.signer])), "it is still that certificate")

        // Ad hoc: valid, and nobody's.
        try await Self.adHocSign(app)
        try await live.verifySignature(app)
        #expect(try await !live.satisfies(app, requirement([ours.signer])))

        // scripts/release.sh's check: the pinned certificate (both hashes), nothing else.
        try await ours.sign(app)
        let pin = { (sha1: String, sha256: String) throws -> String in
            let f = dir.appendingPathComponent("Signers-\(UUID()).swift")
            try Data("public enum ReleaseSigners {\n    public static let current = UpdateSigner.certificate(\n        sha1: \"\(sha1)\",\n        sha256: \"\(sha256)\")\n}\n".utf8).write(to: f)
            return f.path
        }
        #expect(try Self.output(Self.signerScript, ["-f", try pin(ours.sha1, ours.sha256), "check", app.path]).0 == 0)
        #expect(try Self.output(Self.signerScript, ["-f", try pin(ours.sha1, theirs.sha256), "check", app.path]).0 == 1)
        #expect(try Self.output(Self.signerScript, ["-f", try pin(theirs.sha1, theirs.sha256), "check", app.path]).0 == 1)
        #expect(try Self.output(Self.signerScript, ["check", app.path]).0 == 1, "not Luxtable's certificate")
        try await Self.adHocSign(app)
        #expect(try Self.output(Self.signerScript, ["-f", try pin(ours.sha1, ours.sha256), "check", app.path]).0 == 1, "an ad-hoc build is not a release")
        #expect(try Self.output(Self.signerScript, ["check", dir.appendingPathComponent("Missing.app").path]).0 == 1)
    }

    /// The whole way with real signatures. A copy accepts what the signers it was built with
    /// signed, whatever it is signed with itself (here: nothing): an update validly signed by
    /// anyone else is refused, and the right one is downloaded, verified, checked again by the
    /// relauncher and installed.
    @Test func aCopyInstallsOnlyUpdatesByItsReleaseSigners() async throws {
        let dir = Self.temp("end to end")
        defer { try? FileManager.default.removeItem(at: dir) }
        let ours = try await Identity.make(in: Self.temp("id-a", under: dir))
        let theirs = try await Identity.make(in: Self.temp("id-b", under: dir), name: "Someone Else")
        let unknown = try await Self.downloadRig(zip: try await Self.zipOfApp(version: "0.1.19", binary: true) { try await theirs.sign($0) },
                                                 liveChecks: true, signers: [ours.signer])
        defer { try? FileManager.default.removeItem(at: unknown.support.deletingLastPathComponent()) }
        await unknown.updater.download(restart: true)
        #expect(unknown.updater.state == .failed("The download isn’t signed the way this copy of Luxtable is. Nothing was installed."))
        #expect(unknown.system.terminated == 0)
        let adHoc = try await Self.downloadRig(zip: try await Self.zipOfApp(version: "0.1.19", binary: true) { try await Self.adHocSign($0) },
                                               liveChecks: true, signers: [ours.signer])
        defer { try? FileManager.default.removeItem(at: adHoc.support.deletingLastPathComponent()) }
        await adHoc.updater.download(restart: true)
        #expect(adHoc.updater.state == .failed("The download isn’t signed the way this copy of Luxtable is. Nothing was installed."))

        let r = try await Self.downloadRig(zip: try await Self.zipOfApp(version: "0.1.19", binary: true) { try await ours.sign($0) },
                                           liveChecks: true, signers: [ours.signer])
        defer { try? FileManager.default.removeItem(at: r.support.deletingLastPathComponent()) }
        await r.updater.download(restart: false)
        guard case .ready = r.updater.state else { Issue.record("\(r.updater.state)"); return }
        r.updater.applicationWillTerminate(pid: 1)
        let args = try #require(r.system.spawned.first?.1)
        let (status, _) = try await Self.runRelauncher(old: r.installed, new: URL(fileURLWithPath: args[2]),
                                                       backup: URL(fileURLWithPath: args[3]), relaunch: false, in: dir,
                                                       requirement: args[6], version: args[7])
        #expect(status == 0)
        let installed = try PropertyListSerialization.propertyList(
            from: Data(contentsOf: r.installed.appendingPathComponent("Contents/Info.plist")), format: nil) as? [String: Any]
        #expect(installed?["CFBundleShortVersionString"] as? String == "0.1.19")
        #expect(try await UpdateTools.live.satisfies(r.installed, args[6]), "what is installed is the signed update")
    }

    @Test func theFeedIsFetchedOverHTTPSWithOnlyTheVersion() async throws {
        let dir = Self.temp("feed")
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("releases.json")
        try Self.feedJSON().write(to: file)
        let data = try await GitHubReleaseFetcher(version: "0.1.18", url: file, schemes: ["file"]).releases()
        #expect(try ReleaseFeed.releases(from: data).count == 3)
        await #expect(throws: UpdateError.self) { try await GitHubReleaseFetcher(version: "0.1.18", url: file).releases() }
        #expect(ReleaseFeed.url.absoluteString == "https://api.github.com/repos/sbaillar/luxtable/releases?per_page=20")
        #expect(GitHubReleaseFetcher(version: "1.2.3").version == "1.2.3")
    }

    @Test func sheetTexts() throws {
        let rel = try #require(try ReleaseFeed.releases(from: Self.feedJSON()).last)
        let current = "0.1.17"
        #expect(UpdateText.title(.checking) == "Checking for updates…")
        #expect(UpdateText.detail(.checking, current: current, beta: false) == "")
        #expect(UpdateText.detail(.upToDate, current: current, beta: true) == "Luxtable 0.1.17 is the newest version, betas included.")
        #expect(UpdateText.detail(.available(rel), current: current, beta: false) == "You have 0.1.17.")
        #expect(UpdateText.detail(.downloading(rel, 0.426), current: current, beta: false) == "43%")
        #expect(UpdateText.title(.verifying(rel)) == "Checking Luxtable 0.1.18…")
        #expect(UpdateText.detail(.verifying(rel), current: current, beta: false) == "Checking its fingerprint and signature.")
        #expect(UpdateText.title(.ready(rel)) == "Luxtable 0.1.18 is ready to install")
        #expect(UpdateText.detail(.ready(rel), current: current, beta: false).hasPrefix("It installs when you quit Luxtable."))
        #expect(UpdateText.detail(.failed("Nope."), current: current, beta: false) == "Nope.")
    }
}

extension Updater.State {
    /// The offered version, when one is.
    var offered: String? {
        if case .available(let r) = self { return r.version.description }
        return nil
    }
}
