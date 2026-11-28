import Foundation

/// Simulated rsync archive: syncs periodically, reports progress, and goes
/// offline when the target folder's volume is missing (like an unmounted NAS).
/// It comes with a month of plausible run history, so demo mode shows the
/// popover's speed chart and figures.
public final class MockArchiveService: ArchiveService, @unchecked Sendable {
    private let target: String
    private let interval: Duration
    private let step: Duration
    private let isReachable: @Sendable (String) -> Bool
    private let lock = NSLock()
    private var continuations: [UUID: AsyncStream<ArchiveStatus>.Continuation] = [:]
    private var current: ArchiveStatus
    private var loop: Task<Void, Never>?
    private var stopped = false

    public init(target: String, interval: Duration = .seconds(600), step: Duration = .milliseconds(120),
                pending: Int = 14, history: [ArchiveDetail.Run] = MockArchiveService.sampleHistory(now: Date()),
                isReachable: @escaping @Sendable (String) -> Bool = MockArchiveService.volumeMounted) {
        self.target = target
        self.interval = interval
        self.step = step
        self.isReachable = isReachable
        current = ArchiveStatus(state: pending > 0 ? .behind(files: pending) : .idle, target: target, lastSuccess: nil,
                                detail: ArchiveDetail(runs: Array(history.suffix(5).reversed()), history: history))
    }

    deinit { loop?.cancel() }

    /// About two runs a day over the last 30 days for one session: mostly successful
    /// at 40–110 MB/s, a few that went offline, one or two that left a file out. The
    /// same every time (a fixed pseudo-random sequence), relative to `now`.
    public static func sampleHistory(now: Date, session: String = "Demo Session") -> [ArchiveDetail.Run] {
        var seed: UInt64 = 0x5EED
        func next() -> Double { // 0 ..< 1
            seed = seed &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return Double(seed >> 11) / Double(UInt64(1) << 53)
        }
        var runs: [ArchiveDetail.Run] = []
        for i in 0..<56 {
            let started = now.addingTimeInterval(-30 * 86_400 + Double(i) * 46_000 + next() * 20_000)
            guard started < now else { break }
            let roll = next()
            if roll < 0.06 {
                runs.append(.init(session: session, trigger: "interval", outcome: "offline",
                                  message: ArchiveDisplay.offlineText, started: started, duration: .milliseconds(400)))
                continue
            }
            let bytes = Int64(150e6 + next() * 2.5e9)
            let rate = 40e6 + next() * 70e6
            let incomplete = roll < 0.1
            runs.append(.init(session: session, trigger: roll < 0.5 ? "changes" : "interval",
                              outcome: incomplete ? "incomplete" : "succeeded", started: started,
                              duration: .milliseconds(Int64(Double(bytes) / rate * 1000)),
                              problems: incomplete ? ["Capture/DSC01234.ARW: Permission denied"] : [],
                              bytes: bytes, files: Int(bytes / 26_000_000) + 1, filesChecked: 1_200 + i * 9))
        }
        return runs
    }

    /// `/Volumes/<name>/…` targets need that volume; anything else just needs the parent folder.
    public static func volumeMounted(_ path: String) -> Bool {
        let comps = URL(fileURLWithPath: path).pathComponents
        if comps.count >= 3, comps[1] == "Volumes" {
            return FileManager.default.fileExists(atPath: "/Volumes/\(comps[2])")
        }
        return FileManager.default.fileExists(atPath: URL(fileURLWithPath: path).deletingLastPathComponent().path)
    }

    public var status: ArchiveStatus { lock.withLock { current } }

    public func statusUpdates() -> AsyncStream<ArchiveStatus> {
        let id = UUID()
        let (stream, cont) = AsyncStream<ArchiveStatus>.makeStream()
        lock.withLock {
            continuations[id] = cont
            cont.yield(current)
            if loop == nil {
                loop = Task { [weak self] in
                    while !Task.isCancelled {
                        await self?.syncNow()
                        try? await Task.sleep(for: self?.interval ?? .seconds(600))
                    }
                }
            }
        }
        cont.onTermination = { [weak self] _ in self?.lock.withLock { _ = self?.continuations.removeValue(forKey: id) } }
        return stream
    }

    public func syncNow() async {
        guard isReachable(target) else {
            publish { $0.state = .offline }
            return
        }
        let (started, files) = lock.withLock { () -> (Date, Int) in
            stopped = false
            if case .behind(let n) = current.state { return (Date(), n) }
            return (Date(), 1)
        }
        for i in 1...10 {
            if Task.isCancelled { return }
            if lock.withLock({ stopped }) { // Stop: nothing more is copied, nothing was archived
                publish { $0.state = .behind(files: 1) }
                return
            }
            publish { $0.state = .syncing(fraction: Double(i) / 10) }
            try? await Task.sleep(for: step)
        }
        let run = ArchiveDetail.Run(session: "Demo Session", trigger: "on demand", outcome: "succeeded", started: started,
                                    duration: .milliseconds(Int64(Date().timeIntervalSince(started) * 1000)),
                                    bytes: Int64(files) * 25_000_000, files: files)
        publish {
            var detail = $0.detail ?? ArchiveDetail()
            detail.history.append(run)
            detail.runs.insert(run, at: 0)
            $0.detail = detail
            $0.state = .idle
            $0.lastSuccess = Date()
        }
    }

    public func stopSync() async {
        lock.withLock { stopped = true }
    }

    private func publish(_ change: (inout ArchiveStatus) -> Void) {
        let (value, conts) = lock.withLock { () -> (ArchiveStatus, [AsyncStream<ArchiveStatus>.Continuation]) in
            change(&current)
            return (current, Array(continuations.values))
        }
        for c in conts { c.yield(value) }
    }
}
