import Foundation
import OSLog
@testable import LuxtableCore
@testable import LuxtableMac
import Testing

/// Help ▸ Save Diagnostic Report…: enough to diagnose a problem, nothing that names the user's work.
@MainActor
struct DiagnosticReportTests {
    static let mac = SystemFacts(version: "0.5.9", build: "106", core: "0.5.9", os: "Version 26.1", model: "Mac16,10",
                                 chip: "Apple M4", memoryGB: 32, gpu: "Apple M4", language: "en-US")

    /// The report masks private values itself: with private-data logging on (a debugger, a
    /// logging profile) the log holds paths and names in plain text, and they must not
    /// reach a report that is attached to a public issue.
    @Test func theReportMasksWhatTheLogHoldsInPlainText() {
        let salt = Data([1, 2, 3])
        let path = "/Volumes/Wedding 2026/Capture"
        func opened(_ value: LogPiece.Value) -> [LogPiece] {
            [LogPiece(text: "opened ", format: "%{private,mask.hash}s", value: value),
             LogPiece(text: ": ", format: "%ld", value: .number("12")),
             LogPiece(text: " photos, state ", format: "%{public}s", value: .text("mounted")),
             LogPiece(text: " from ", format: "%s", value: .text("nas.example.org")),
             LogPiece(text: " again ", format: "%{private}s", value: value),
             LogPiece(text: " done", format: "", value: .none)]
        }
        // As the system stores it (private values already masked): used as it is.
        let masked = "opened <mask.hash: 'q5U06zHYc+SPKjPwmWFyHw=='>: 12 photos"
        let stored = [LogPiece(text: "opened ", format: "%{private,mask.hash}s", value: .none),
                      LogPiece(text: ": ", format: "%ld", value: .number("12")), LogPiece(text: " photos", format: "", value: .none)]
        #expect(AppLog.line(stored, composed: masked, salt: salt) == masked)
        #expect(AppLog.line([], composed: "retry requested", salt: salt) == "retry requested")

        // The log still holds them readable: the report masks every value not logged as public.
        let line = AppLog.line(opened(.text(path)), composed: "opened \(path): 12 photos …", salt: salt)
        #expect(!line.contains("Wedding") && !line.contains("/Volumes") && !line.contains("nas.example.org"), "\(line)")
        #expect(line.hasPrefix("opened <masked: '") && line.contains(": 12 photos, state mounted from <masked: '") && line.hasSuffix(" done"))
        let masks = line.components(separatedBy: "<masked: '").dropFirst().map { String($0.prefix(8)) }
        #expect(masks.count == 3 && masks[0] == masks[2] && masks[0] != masks[1], "equal values match, others don't: \(masks)")
        // Another report's masks differ (a mask can't be matched against guesses), and a
        // private value the system already hid stays hidden.
        let other = AppLog.line(opened(.text(path)), composed: "", salt: Data([9]))
        #expect(!other.contains(masks[0]))
        var mixed = opened(.text(path))
        mixed[4].value = .none
        #expect(AppLog.line(mixed, composed: "", salt: salt).contains(" again <private> done"))
        // A number marked private is masked too; a plain count is not.
        let count = [LogPiece(text: "id ", format: "%{private}ld", value: .number("4242"))]
        #expect(!AppLog.line(count, composed: "id 4242", salt: salt).contains("4242"))
        #expect(LogPiece(text: "", format: "%ld", value: .number("3")).isPublic)
        #expect(!LogPiece(text: "", format: "%s", value: .text("x")).isPublic)
    }

    /// The real log: what this process logged comes back with its private values masked.
    @Test func theRealLogComesBackMasked() {
        let secret = "lt-diagnostic-secret-\(UUID().uuidString)"
        AppLog.session.notice("opened \(secret, privacy: .private(mask: .hash)): \(7) photos, \(secret, privacy: .private) \("ok", privacy: .public)")
        let lines = AppLog.recentLines()
        guard let line = lines.last(where: { $0.contains(": 7 photos") }) else { return } // the log can't be read here
        #expect(!line.contains(secret), "\(line)")
        #expect(line.hasSuffix(" ok") && line.contains(" session notice  opened <"))
    }

    @Test func theReportSaysWhatIsOpenWithoutNamingIt() async throws {
        let m = makeModel()
        await m.start()
        let session = try #require(m.currentSession)
        AppLog.session.notice("diagnostic report test line")
        let r = m.diagnosticReport(system: Self.mac, now: Date(timeIntervalSince1970: 1_795_000_000), log: ["21:41:07 import notice  done"])
        let text = r.text
        #expect(text.contains("Luxtable  0.5.9 (106)"))
        #expect(text.contains("Mac16,10, Apple M4") && text.contains("32 GB"))
        #expect(text.contains("open, \(m.photos.count) photos, 0 videos"))
        #expect(text.contains("archive ") && text.contains("google-photos "))
        #expect(text.contains("  21:41:07 import notice  done"))
        #expect(!text.contains(session.name) && !text.contains(session.url.path), "the session is counted, never named")
        let photo = try #require(m.focusedPhoto)
        #expect(!text.contains(photo.filename), "nor is a photo")
        #expect(r.fileName.hasPrefix("Luxtable Diagnostic Report 20") && r.fileName.hasSuffix(".txt"))
    }

    @Test func nothingOpenAndNothingLoggedStillMakeAReport() {
        let r = DiagnosticReport(date: Date(), sections: [Self.mac.section, .init("Empty", [])], log: [])
        #expect(r.text.contains("(nothing logged)"))
        #expect(!r.text.contains("Empty"), "a section with nothing in it is left out")
        var bare = Self.mac
        bare.build = ""
        #expect(bare.section.rows[0].value == "0.5.9")
    }

    @Test func statesAreInPlainWords() {
        #expect(AppModel.words(ArchiveStatus.State.failed("rsync: /Volumes/Photos: no route")) == "last run failed")
        #expect(AppModel.words(ArchiveStatus.State.behind(files: 3)) == "behind by 3")
        #expect(AppModel.words(ArchiveStatus.State.syncing(fraction: 0.5)) == "syncing")
        #expect(AppModel.words(ArchiveStatus.State.problems(count: 2)) == "archived with 2 problems")
        #expect([ArchiveStatus.State.idle, .offline, .notArchived, .unavailable("x")].map(AppModel.words)
            == ["up to date", "offline", "not archived yet", "not available"])
        #expect(AppModel.words(RawlerHelper.State.installed("0.7.1")) == "installed (rawler 0.7.1)")
        #expect([RawlerHelper.State.notInstalled, .downloading(0.3), .installed(""), .failed("x")].map(AppModel.words)
            == ["not installed", "downloading", "installed", "failed"])
        #expect(AppModel.words(SaveCoordinator.State.failed("disk full", pending: 2)) == "2 not saved (failed)")
        #expect(AppModel.words(SaveCoordinator.State.dropped("closed", count: 1)) == "1 not saved (dropped)")
        #expect([SaveCoordinator.State.saved, .pending(1), .saving].map(AppModel.words) == ["saved", "saving", "saving"])
    }

    @Test func thisMacAndThisRunsLogAreRead() {
        let mac = SystemFacts.current()
        #expect(!mac.os.isEmpty && !mac.model.isEmpty && mac.memoryGB > 0)
        #expect(SystemFacts.sysctl("no.such.name").isEmpty)
        AppLog.session.notice("diagnostic report marker \(4242, privacy: .public)")
        let lines = AppLog.recentLines()
        #expect(lines.contains { $0.contains("session notice") && $0.contains("diagnostic report marker 4242") })
        #expect(AppLog.recentLines(limit: 1).count <= 1)
        #expect([OSLogEntryLog.Level.debug, .info, .notice, .error, .fault, .undefined].map(AppLog.level) == ["debug", "info", "notice", "error", "fault", "other"])
    }

    @Test func theGuideIsTheOneInTheAppElseOnline() {
        #expect(HelpMenu.guide(in: Bundle(for: BundleProbe.self)) == HelpMenu.onlineGuide, "a bundle without the PDF")
        #expect(HelpMenu.newIssue.absoluteString.hasSuffix("issues/new?template=bug.yml"))
    }
}

private final class BundleProbe {}
