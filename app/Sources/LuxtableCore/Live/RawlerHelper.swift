import CryptoKit
import LuxtableFFI
import Foundation
import Observation

/// The rawler helper (`crates/lt-rawler`, docs/RAWDEC.md): `luxtable-rawler`, a separate
/// program that runs the LGPL-2.1 rawler decoder for what Luxtable's own decoders don't
/// cover (CR3, RAF, ORF, RW2, the colour data of non-DNG cameras, HDR and panorama DNGs).
/// Luxtable doesn't contain it. The user downloads it (Settings ▸ RAW, or the viewer's
/// banner): the pinned GitHub release asset, checked by SHA-256, installed as
/// `<support>/Helpers/luxtable-rawler` in one rename. The Rust core then runs it for
/// those files. The support folder is one any program of the user's can write to, so the
/// hash is checked again at every launch, and the core runs the helper only while its file
/// is the one that was hashed (`activate`). `LT_RAWLER_HELPER` names another one in
/// development builds and tests only (`DeveloperModes`).
@MainActor @Observable
public final class RawlerHelper {
    public enum State: Equatable, Sendable {
        case notInstalled
        case downloading(Double)
        /// In use: the rawler version it links.
        case installed(String)
        /// Downloaded or installed, but it doesn't run or the download failed: why.
        case failed(String)
    }

    /// The pinned download (`scripts/build-rawler-helper.sh` prints the hash and size).
    public struct Release: Sendable, Equatable {
        public var url: URL
        public var sha256: String
        public var size: Int64
    }

    /// The helper published with this build. A new helper is a new release tag here.
    public nonisolated static let release = Release(
        url: URL(string: "https://github.com/sbaillar/luxtable/releases/download/rawler-helper-2/luxtable-rawler-macos-arm64")!,
        sha256: "bc22948c1758598f394d426c3a95e78394c692e6818410a2653b6b18144a0960",
        size: 5_787_312)

    /// The app's, in `<support>/Helpers`.
    public static let shared = RawlerHelper(root: AppPaths.support.appendingPathComponent("Helpers", isDirectory: true))

    public private(set) var state: State = .notInstalled
    @ObservationIgnored let root: URL
    @ObservationIgnored let release: Release
    @ObservationIgnored private let downloader: any ModelDownloader
    /// Tells the core which helper to run, and the stamp of the file that was checked
    /// (`nil`: none); returns its rawler version.
    @ObservationIgnored private let use: @Sendable (String?, HelperStamp?) throws -> String?
    @ObservationIgnored private var running: Task<Void, Error>?

    public init(root: URL, release: Release = RawlerHelper.release,
                downloader: any ModelDownloader = URLSessionModelDownloader(),
                use: @escaping @Sendable (String?, HelperStamp?) throws -> String? = {
                    try setRawlerHelper(path: $0, stamp: $1)
                }) {
        self.root = root
        self.release = release
        self.downloader = downloader
        self.use = use
    }

    /// Where the helper is installed.
    public var executable: URL { root.appendingPathComponent("luxtable-rawler") }

    public var isDownloading: Bool {
        if case .downloading = state { return true }
        return false
    }

    /// Whether a develop failure's reason is the core asking for the helper.
    public nonisolated static func isNeeded(_ reason: String) -> Bool { reason.contains("rawler helper") }

    /// Use the installed helper, if there is one (at launch, and after an install), once
    /// its bytes are the pinned release's. The core asks it who it is first (one short
    /// process run), and from then on runs it only while its file carries the stamp taken
    /// here: a file put in its place later is never run.
    public func activate() {
        guard FileManager.default.isExecutableFile(atPath: executable.path) else {
            state = .notInstalled
            return
        }
        do {
            let stamp = try Self.checked(executable, against: release)
            state = .installed(try use(executable.path, stamp) ?? "")
        } catch let e as NotThePinnedHelper {
            _ = try? use(nil, nil)
            state = .failed(Self.message(e))
        } catch {
            state = .failed(Self.message(error))
        }
    }

    /// The installed file isn't the release this build pins.
    struct NotThePinnedHelper: Error, LocalizedError {
        var errorDescription: String? {
            String(localized: "The installed RAW helper isn’t the one this version of Luxtable uses. Download it again in Settings ▸ RAW.")
        }
    }

    /// The stamp of `file` once its bytes are `release`'s: hashed and stamped through one
    /// open file (never a link), so what the stamp names is what was hashed.
    nonisolated static func checked(_ file: URL, against release: Release) throws -> HelperStamp {
        let fd = open(file.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw NotThePinnedHelper() }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var before = stat()
        guard fstat(fd, &before) == 0, before.st_mode & S_IFMT == S_IFREG, Int64(before.st_size) == release.size else {
            throw NotThePinnedHelper()
        }
        var hash = SHA256()
        var left = release.size
        while left > 0, let chunk = try handle.read(upToCount: Int(min(left, 1 << 20))), !chunk.isEmpty {
            hash.update(data: chunk)
            left -= Int64(chunk.count)
        }
        var after = stat()
        guard left == 0, fstat(fd, &after) == 0, stamp(after) == stamp(before),
              hash.finalize().map({ String(format: "%02x", $0) }).joined() == release.sha256 else {
            throw NotThePinnedHelper()
        }
        return stamp(after)
    }

    /// What the core compares before each run (`lt_raw::HelperStamp`, the same arithmetic).
    nonisolated static func stamp(_ s: stat) -> HelperStamp {
        HelperStamp(device: UInt64(bitPattern: Int64(s.st_dev)), inode: UInt64(s.st_ino), size: UInt64(s.st_size),
                    modifiedNs: Int64(s.st_mtimespec.tv_sec) * 1_000_000_000 + Int64(s.st_mtimespec.tv_nsec),
                    changedNs: Int64(s.st_ctimespec.tv_sec) * 1_000_000_000 + Int64(s.st_ctimespec.tv_nsec))
    }

    /// Fetch, check, install and use the helper (one run at a time). After `cancel()`
    /// this throws `CancellationError` and an earlier install is left as it was.
    public func download() async throws {
        if let running { return try await running.value }
        state = .downloading(0)
        let task = Task { try await self.fetch() }
        running = task
        defer { running = nil }
        do {
            try await task.value
        } catch {
            if error is CancellationError || task.isCancelled {
                activate()
                throw CancellationError()
            }
            state = .failed(Self.message(error))
            throw error
        }
        activate()
        if case .failed(let m) = state { throw RawlerHelperError(message: m) }
    }

    public func cancel() {
        running?.cancel()
    }

    /// Stop using the helper and delete it (a program Luxtable downloaded, never a
    /// photo): files that need it go back to their embedded previews.
    public func remove() {
        _ = try? use(nil, nil)
        try? FileManager.default.removeItem(at: executable)
        state = .notInstalled
    }

    private func fetch() async throws {
        let fm = FileManager.default
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        let staging = root.appendingPathComponent(".luxtable-rawler-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: staging) }
        let total = Double(max(release.size, 1))
        do {
            try await ModelFiles.fetch(release.url, to: staging, sha256: release.sha256, size: release.size,
                                       path: "luxtable-rawler", using: downloader, progress: { [weak self] bytes in
                let f = min(1, Double(bytes) / total)
                Task { @MainActor in if case .downloading = self?.state { self?.state = .downloading(f) } }
            })
        } catch let e as ModelFetchError {
            switch e {
            case .download(let m): throw RawlerHelperError(message: String(localized: "The RAW helper couldn’t be downloaded: \(m)"))
            case .checksum: throw RawlerHelperError(message: String(localized: "The downloaded RAW helper isn’t the expected file (checksum mismatch)."))
            }
        }
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: staging.path)
        try Task.checkCancellation()
        if fm.fileExists(atPath: executable.path) {
            _ = try fm.replaceItemAt(executable, withItemAt: staging)
        } else {
            try fm.moveItem(at: staging, to: executable)
        }
    }

    static func message(_ error: Error) -> String {
        if let e = error as? DsError { return RenderError(e).message }
        return (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }
}

public struct RawlerHelperError: Error, Equatable, LocalizedError {
    public var message: String
    public var errorDescription: String? { message }
}

/// What Settings ▸ RAW and the viewer's banner say about the helper.
public enum RawlerHelperText {
    /// The download's size, e.g. "5.8 MB".
    public static var size: String {
        ByteCountFormatter.string(fromByteCount: RawlerHelper.release.size, countStyle: .file)
    }

    public static func status(_ state: RawlerHelper.State) -> String {
        switch state {
        case .notInstalled: String(localized: "Not installed")
        case .downloading(let f): String(localized: "Downloading… \(Int((f * 100).rounded()))%")
        case .installed(let v): v.isEmpty ? String(localized: "Installed") : String(localized: "Installed (rawler \(v))")
        case .failed(let m): m
        }
    }
}
