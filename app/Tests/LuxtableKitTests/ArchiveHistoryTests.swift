import Foundation
import LuxtableFFI
import Testing
@testable import LuxtableCore

/// The archive popover's history: per-run figures through the FFI, the chart's marks,
/// the figures under it, and the demo's sample history.
@Suite struct ArchiveHistoryTests {
    typealias Run = ArchiveDetail.Run
    let now = Date(timeIntervalSince1970: 1_800_000_000)

    func run(_ outcome: String = "succeeded", daysAgo: Double = 1, seconds: Double = 10, bytes: Int64? = 100_000_000,
             files: Int? = 4, checked: Int? = nil, session: String = "Trip") -> Run {
        Run(session: session, trigger: "changes", outcome: outcome, message: outcome == "failed" ? "The archive disk is full." : nil,
            started: now.addingTimeInterval(-daysAgo * 86_400), duration: .milliseconds(Int64(seconds * 1000)),
            bytes: bytes, files: files, filesChecked: checked)
    }

    @Test func historyAndFiguresComeThroughTheFFI() {
        let r = ArchiveRun(session: "Trip", trigger: "changes", outcome: "succeeded", message: nil, startedMs: 1_000,
                           durationMs: 2_000, warnings: [], problems: [], bytesTransferred: 5_000_000,
                           filesTransferred: 3, filesChecked: 120)
        let o = ArchiveOverview(enabled: true,
                                target: TargetCheck(path: "/t", available: true, timedOut: false, reason: nil, fsType: nil),
                                rsync: nil, rsyncError: nil, sessions: [], runs: [r], history: [r, r])
        let d = RustArchiveService.status(o, settings: ArchiveSettingsSnapshot(enabled: true, target: "/t", intervalMinutes: 10)).detail
        #expect(d?.history.count == 2)
        let mapped = d?.runs.first
        #expect(mapped?.bytes == 5_000_000 && mapped?.files == 3 && mapped?.filesChecked == 120)
        #expect(mapped?.started == Date(timeIntervalSince1970: 1))
        // Unknown figures stay unknown; a duration from a hand-edited file can't trap.
        let odd = RustArchiveService.run(ArchiveRun(session: "S", trigger: "t", outcome: "failed", message: nil,
                                                    startedMs: 0, durationMs: .max, warnings: [], problems: []))
        #expect(odd.bytes == nil && odd.files == nil && odd.filesChecked == nil)
        #expect(odd.duration == .milliseconds(Int64.max))
    }

    @Test func aRunsSpeedIsWhatItSentOverWhatItTook() {
        #expect(ArchiveDisplay.bytesPerSecond(run(seconds: 4, bytes: 200_000_000)) == 50_000_000)
        #expect(ArchiveDisplay.bytesPerSecond(run(bytes: 0)) == nil, "nothing sent")
        #expect(ArchiveDisplay.bytesPerSecond(run(bytes: nil)) == nil, "not known")
        #expect(ArchiveDisplay.bytesPerSecond(run(seconds: 0)) == nil)
        #expect(ArchiveDisplay.rateText(48_000_000) == "48 MB/s")
        #expect(ArchiveDisplay.rateText(.nan) == "–" && ArchiveDisplay.rateText(-1) == "–")
        #expect(ArchiveDisplay.historyPeriod() == "Last 30 days")
    }

    @Test func theSummaryCoversThePeriodAndTheRunsThatRan() {
        let runs = [
            run(daysAgo: 40, bytes: 9_000_000_000), // before the period
            run(seconds: 10, bytes: 100_000_000, files: 4),
            run(seconds: 30, bytes: 500_000_000, files: 10),
            run(seconds: 2, bytes: 0, files: 0), // nothing to send
            run("incomplete", seconds: 8, bytes: nil, files: nil),
            run("failed", seconds: 1, bytes: nil, files: nil),
            run("cancelled", bytes: nil, files: nil),
            run("busy", bytes: nil, files: nil),
        ]
        let s = ArchiveDisplay.historySummary(runs, now: now)
        #expect(s.runs == 6, "busy and old runs don't count")
        #expect(s.succeeded == 3)
        #expect(s.successRate == 3.0 / 5.0, "a stopped run is neither")
        #expect(s.bytes == 600_000_000 && s.files == 14)
        #expect(abs((s.averageRate ?? 0) - 15_000_000) < 1, "600 MB over 40 s: the runs that sent something, weighted by time")
        #expect(s.averageDuration == .milliseconds(12_500), "(10 + 30 + 2 + 8) / 4 finished runs")
        let figures = ArchiveDisplay.historyFigures(s)
        #expect(figures.map(\.title) == ["Avg speed", "Data sent", "Files sent", "Runs", "Succeeded", "Avg run"])
        #expect(figures.map(\.value) == ["15 MB/s", "600 MB", "14", "6", "60%", "13 s"])
    }

    @Test func noRunsOrOneRunIsShownPlainly() {
        let empty = ArchiveDisplay.historySummary([], now: now)
        #expect(empty == ArchiveDisplay.HistorySummary())
        #expect(ArchiveDisplay.historyFigures(empty).map(\.value) == ["–", "Zero KB", "0", "0", "–", "–"])
        #expect(ArchiveDisplay.chartPoints([], now: now).isEmpty)
        let one = ArchiveDisplay.historySummary([run(seconds: 2, bytes: 100_000_000)], now: now)
        #expect(one.runs == 1 && one.successRate == 1 && one.averageRate == 50_000_000)
        #expect(ArchiveDisplay.historyFigures(one).map(\.value)[4] == "100%")
        // Only stopped runs: no rate to give.
        #expect(ArchiveDisplay.historySummary([run("cancelled")], now: now).successRate == nil)
    }

    @Test func theChartHasOneMarkPerMeasuredRunAndFailuresOnTheBaseline() {
        let runs = [
            run(seconds: 2, bytes: 100_000_000, session: "A"),
            run(seconds: 1, bytes: 0),
            run("cancelled", bytes: nil),
            run("failed", bytes: nil, session: "B"),
            run("incomplete", seconds: 4, bytes: 40_000_000, session: "C"),
            run(daysAgo: 31),
        ]
        let p = ArchiveDisplay.chartPoints(runs, now: now)
        #expect(p.map(\.megabytesPerSecond) == [50, 0, 10])
        #expect(p.map(\.failed) == [false, true, true], "a run that left files out is drawn apart too")
        #expect(p.map(\.label) == ["A: 50 MB/s", "B: The archive disk is full.", "C: 10 MB/s"])
        #expect(Set(p.map(\.id)).count == p.count, "unique, even for runs started together")
        let twins = ArchiveDisplay.chartPoints([run(), run()], now: now)
        #expect(Set(twins.map(\.id)).count == 2)
        // An offline run without a message says its outcome.
        var offline = run("offline", bytes: nil)
        offline.message = nil
        #expect(ArchiveDisplay.chartPoints([offline], now: now).first?.label == "Trip: offline")
    }

    @Test func aRunLineSaysWhatItSent() {
        #expect(ArchiveDisplay.sentLine(run(seconds: 2, bytes: 100_000_000, files: 4, checked: 1_200))
            == "100 MB, 4 of 1,200 files at 50 MB/s")
        #expect(ArchiveDisplay.sentLine(run(bytes: 0, files: 0)) == "Zero KB, 0 files")
        #expect(ArchiveDisplay.sentLine(run(seconds: 1, bytes: 2_000_000, files: 1)) == "2 MB, 1 file at 2 MB/s")
        #expect(ArchiveDisplay.sentLine(run("failed", bytes: nil, files: nil)) == nil)
        #expect(ArchiveDisplay.runLine(run(seconds: 2, bytes: 100_000_000, files: 4))
            == "Trip · changes · succeeded in 2.0 s · 100 MB, 4 files at 50 MB/s")
    }

    @Test func theDemoHasAMonthOfPlausibleHistory() {
        let h = MockArchiveService.sampleHistory(now: now)
        #expect(h == MockArchiveService.sampleHistory(now: now), "the same every time")
        #expect(h.count > 40 && h.allSatisfy { $0.started < now && $0.started > now.addingTimeInterval(-31 * 86_400) })
        #expect(zip(h, h.dropFirst()).allSatisfy { $0.started < $1.started }, "oldest first")
        let points = ArchiveDisplay.chartPoints(h, now: now)
        #expect(points.contains { $0.failed } && points.contains { !$0.failed })
        #expect(points.filter { !$0.failed }.allSatisfy { (40...110).contains($0.megabytesPerSecond) })
        let s = ArchiveDisplay.historySummary(h, now: now)
        #expect(s.successRate.map { $0 > 0.8 && $0 < 1 } == true)
        // The mock shows it, and adds each run it makes.
        let mock = MockArchiveService(target: "/tmp", step: .milliseconds(1), pending: 3, history: h, isReachable: { _ in true })
        #expect(mock.status.detail?.history == h && mock.status.detail?.runs.count == 5)
        #expect(mock.status.detail?.runs.first == h.last, "newest first")
    }

    @Test func aMockRunJoinsTheHistory() async {
        let mock = MockArchiveService(target: "/tmp", step: .milliseconds(1), pending: 3, history: [], isReachable: { _ in true })
        await mock.syncNow()
        let d = mock.status.detail
        #expect(d?.history.count == 1 && d?.runs.count == 1)
        #expect(d?.history.first?.bytes == 75_000_000 && d?.history.first?.files == 3)
    }
}
