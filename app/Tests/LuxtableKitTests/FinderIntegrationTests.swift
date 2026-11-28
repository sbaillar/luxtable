import CoreTransferable
import Foundation
@testable import LuxtableCore
import Testing
import UniformTypeIdentifiers

/// Photos dragged out to the Finder, and folders the Finder asks Luxtable to open.
@MainActor
struct FinderIntegrationTests {
    private func scratch() throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("lt-finder-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    @Test func aDraggedPhotoArrivesAsACopyAndTheOriginalStays() async throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let original = dir.appendingPathComponent("DSC00001.ARW")
        try Data("raw bytes".utf8).write(to: original)
        let drop = dir.appendingPathComponent("dropped", isDirectory: true)
        try FileManager.default.createDirectory(at: drop, withIntermediateDirectories: true)

        let file = PhotoFile(id: PhotoID(1), url: original)
        #expect(PhotoFile.exportedContentTypes() == [.data])
        let received = try await file.export(to: drop, contentType: UTType.data)
        #expect(received.lastPathComponent == "DSC00001.ARW", "under the photo's own name")
        #expect(received.standardizedFileURL != original.standardizedFileURL, "a copy, never the original")
        #expect(try Data(contentsOf: received) == Data("raw bytes".utf8))
        try FileManager.default.removeItem(at: received) // whatever the receiver does with its copy…
        #expect(try Data(contentsOf: original) == Data("raw bytes".utf8), "…the session's file is untouched")
    }

    @Test func aDragCarriesTheSelectionInBrowserOrderAndOnlyRealFiles() async throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let m = makeModel()
        await m.start()
        let ids = Array(m.visibleIDs.prefix(4))
        // The demo photos have no file: give three of them one (the third's is missing).
        for (n, id) in ids.prefix(3).enumerated() {
            let url = dir.appendingPathComponent("P\(n).ARW")
            if n != 2 { try Data([UInt8(n)]).write(to: url) }
            m.updatePhotos([id], label: "file") { $0.url = url }
        }
        m.focus(ids[2], extend: false)
        m.focus(ids[0], extend: true)
        #expect(m.dragSelection == Array(ids.prefix(3)), "the browser's order, not the order of selection")
        let files = m.dragFiles(for: [ids[3], ids[2], ids[1], ids[0]])
        #expect(files.map(\.id) == [ids[0], ids[1]], "a missing original and a photo without a file are left out")
        #expect(files.map(\.url.lastPathComponent) == ["P0.ARW", "P1.ARW"])
        #expect(m.dragFiles(for: []).isEmpty)
    }

    @Test func aFolderFromTheFinderAtLaunchOpensInsteadOfTheLastSession() async throws {
        let store = RecordingFolderStore()
        let m = makeModel(store: store)
        let folder = URL(fileURLWithPath: "/tmp/lt-finder-shoot", isDirectory: true)
        m.openFromFinder(folder) // the launch itself: nothing is opened before start()
        #expect(m.pendingFolder == folder)
        #expect(await store.opened.isEmpty)
        await m.start()
        #expect(m.currentSession == nil, "the last session is not reopened first")
        await m.openPendingFolder()
        await m.openTask?.value
        #expect(await store.opened == [folder])
        #expect(m.pendingFolder == nil)
        #expect(m.currentSession?.url == folder)
    }

    @Test func aFolderFromTheFinderWhileRunningOpensAtOnceAndAFileMeansItsFolder() async throws {
        let store = RecordingFolderStore()
        let m = makeModel(store: store)
        await m.start()
        await m.openPendingFolder() // nothing pending
        #expect(await store.opened.isEmpty)
        m.openFromFinder(URL(fileURLWithPath: "/tmp/lt-finder-shoot/DSC00001.ARW"))
        try await eventually { await store.opened.count == 1 }
        #expect(await store.opened.first?.path == "/tmp/lt-finder-shoot")
        m.openFromFinder(URL(string: "https://example.com/folder")!)
        try await Task.sleep(for: .milliseconds(30))
        #expect(await store.opened.count == 1, "only files and folders")
    }

    /// A folder that isn't a session yet becomes one only once the user said so, when it
    /// came from a drop or the Finder; one picked in the open panel is not asked about.
    @Test func aDroppedFolderIsAskedAboutBeforeItBecomesASession() async throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let shoot = dir.appendingPathComponent("Shoot", isDirectory: true)
        try FileManager.default.createDirectory(at: shoot, withIntermediateDirectories: true)
        let photo = shoot.appendingPathComponent("DSC00001.ARW")
        try Data("raw".utf8).write(to: photo)
        let store = RecordingFolderStore()
        let m = makeModel(store: store)
        await m.start()
        await m.openPendingFolder()
        var asked: [OpenFolderAlert] = []
        var answer = false
        m.confirmOpen = { asked.append($0); return answer }

        await m.openUnpicked(shoot)
        #expect(asked.count == 1 && asked[0].title == "Open “Shoot” as a session?")
        #expect(asked[0].message.contains(".lt") && !asked[0].message.contains("DSC00001"))
        #expect(await store.opened.isEmpty, "Cancel: nothing is opened, nothing is written")
        #expect(!FileManager.default.fileExists(atPath: shoot.appendingPathComponent(".lt").path))

        // A dropped photo means its folder, and the question says which file it was.
        m.openFromFinder(photo)
        await settled { asked.count == 2 }
        #expect(asked[1].title == "Open “Shoot” as a session?" && asked[1].message.hasPrefix("“DSC00001.ARW” is in this folder"))
        #expect(await store.opened.isEmpty)

        answer = true
        await m.openUnpicked(shoot, file: photo)
        #expect(asked.count == 3)
        #expect(await store.opened.map(\.lastPathComponent) == ["Shoot"])

        // Already a session (in the list, or with its data folder): opened without a question.
        await m.openUnpicked(shoot)
        let other = dir.appendingPathComponent("Other", isDirectory: true)
        try FileManager.default.createDirectory(at: other.appendingPathComponent(".lt"), withIntermediateDirectories: true)
        await m.openUnpicked(other)
        #expect(asked.count == 3)
        #expect(await store.opened.map(\.lastPathComponent) == ["Shoot", "Shoot", "Other"])

        // File ▸ Open Folder…: the user picked it in the panel, that is the confirmation.
        let picked = dir.appendingPathComponent("Picked", isDirectory: true)
        try FileManager.default.createDirectory(at: picked, withIntermediateDirectories: true)
        await m.openFolder(picked)
        let last = await store.opened.last
        #expect(asked.count == 3 && last?.lastPathComponent == "Picked")
    }

    /// Never a session, however it was asked for: the home folder itself, a whole disk
    /// Luxtable would write to, a hidden folder.
    @Test func theHomeFolderAWholeDiskAndHiddenFoldersAreNotOpenedAsSessions() async throws {
        let home = URL(fileURLWithPath: "/Users/someone", isDirectory: true)
        func check(_ path: String, known: [URL] = [], root: Bool = false, holds: Bool = true, data: Bool = false) -> FolderOpenCheck {
            FolderOpenCheck.of(URL(fileURLWithPath: path, isDirectory: true), known: known, home: home,
                               isVolumeRoot: { _ in root }, canHoldSession: { _ in holds }, hasData: { _ in data })
        }
        #expect(check("/Users/someone") == .refused)
        #expect(check("/") == .refused)
        #expect(check("/", root: true, holds: false) == .refused, "the startup disk, written to or not")
        #expect(check("/Users/someone/.ssh") == .refused)
        #expect(check("/Volumes/Photos", root: true) == .refused)
        #expect(check("/Volumes/CARD", root: true, holds: false) == .new, "a card: nothing is written to it")
        #expect(check("/Users/someone/Pictures/Shoot") == .new)
        #expect(check("/Users/someone/Pictures") == .new)
        // What already is a session opens as before, whatever it is.
        #expect(check("/Users/someone", data: true) == .session)
        #expect(check("/Volumes/Photos", known: [URL(fileURLWithPath: "/Volumes/Photos")], root: true) == .session)
        #expect(FolderOpenCheck.isVolumeRoot(URL(fileURLWithPath: "/")))
        #expect(!FolderOpenCheck.isVolumeRoot(FileManager.default.temporaryDirectory))
        #expect(!FolderOpenCheck.isVolumeRoot(URL(fileURLWithPath: "/nonexistent/folder")))

        // The app refuses them and says so, also for a folder picked in the panel.
        let store = RecordingFolderStore()
        let m = makeModel(store: store)
        await m.start()
        m.confirmOpen = { _ in true }
        await m.openFolder(URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true))
        await m.openUnpicked(URL(fileURLWithPath: "/", isDirectory: true))
        await m.openUnpicked(URL(fileURLWithPath: NSHomeDirectory() + "/.luxtable-hidden-test", isDirectory: true))
        #expect(await store.opened.isEmpty)
        #expect(m.toast?.message.contains("can’t be opened as a session") == true)
    }

    /// Opening a folder never puts it in the archive by itself: the archive popover offers
    /// Archive This Folder, and only that registers it for archiving.
    @Test func aFolderOpenedInPlaceIsArchivedOnlyWhenTheUserAsks() async throws {
        let store = RecordingFolderStore()
        let m = makeModel(store: store)
        await m.start()
        await m.openFolder(URL(fileURLWithPath: "/tmp/lt-finder-archive", isDirectory: true))
        await settled { m.canArchiveThisFolder }
        #expect(m.canArchiveThisFolder)
        #expect(await store.archived.isEmpty)
        await m.archiveThisFolder()
        #expect(await store.archived == ["lt-finder-archive"])
        #expect(!m.canArchiveThisFolder, "asked once")
        await m.archiveThisFolder() // nothing more to ask
        #expect(await store.archived.count == 1)
    }

    /// The live store: a folder opened in place says it isn't archived until asked, and
    /// remembers the answer in its store.
    @Test func theLiveStoreArchivesAFolderOpenedInPlaceOnlyOnceAsked() async throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let shoot = dir.appendingPathComponent("Shoot", isDirectory: true)
        try FileManager.default.createDirectory(at: shoot, withIntermediateDirectories: true)
        func open() async throws -> (RustSessionStore, SessionInfo) {
            let store = RustSessionStore(recents: RecentFolders(defaults: UserDefaults(suiteName: testSuiteName())!),
                                         storeBase: dir.appendingPathComponent("stores"))
            return (store, try await store.add(folder: shoot))
        }
        let (store, info) = try await open()
        guard await store.archivesInPlace(info) != nil else { return } // a temporary folder that can't hold a session
        #expect(await store.archivesInPlace(info) == false)
        try await store.archiveThisFolder(info)
        #expect(await store.archivesInPlace(info) == true)
        await store.close(info)
        let (again, same) = try await open()
        #expect(await again.archivesInPlace(same) == true, "kept for the next open")
        let unknown = SessionInfo(name: "x", url: dir, photoCount: 0, createdAt: Date())
        #expect(await again.archivesInPlace(unknown) == nil)
        await #expect(throws: (any Error).self) { try await again.archiveThisFolder(unknown) }
    }

    /// Wait (a little) for something on the main actor.
    private func settled(_ condition: () -> Bool) async {
        for _ in 0..<400 where !condition() { try? await Task.sleep(for: .milliseconds(5)) }
    }

    private func eventually(_ condition: @Sendable () async -> Bool) async throws {
        for _ in 0..<400 {
            if await condition() { return }
            try await Task.sleep(for: .milliseconds(5))
        }
        Issue.record("timed out")
    }
}

/// Opens any folder as an empty session and remembers which ones it was asked for.
private actor RecordingFolderStore: FolderSessionOpening, InPlaceArchiving {
    private(set) var opened: [URL] = []
    /// Folders the user chose to archive (Archive This Folder).
    private(set) var archived: [String] = []
    func archivesInPlace(_ session: SessionInfo) async -> Bool? { archived.contains(session.name) }
    func archiveThisFolder(_ session: SessionInfo) async throws { archived.append(session.name) }
    private var sessions: [SessionInfo] = []
    func listSessions() async throws -> [SessionInfo] { sessions }
    func photos(in session: SessionInfo) async throws -> [Photo] { [] }
    func albums(in session: SessionInfo) async throws -> [Album] { [] }
    func createSession(named name: String) async throws -> SessionInfo { throw MockError.invalid("no") }
    func save(photos: [Photo]) async throws {}
    func edit(for id: PhotoID) async throws -> EditState { EditState() }
    func save(edits: [PhotoID: EditState]) async throws {}
    var lastFailures: [URL] { [] }
    func removeMissing(_ ids: [PhotoID]) async throws {}
    func locate(_ id: PhotoID, at url: URL) async throws {}
    func restorePrevious(_ id: PhotoID) async throws {}
    func dismissFileChanged(_ id: PhotoID) async throws {}
    func restoreToFolder(_ id: PhotoID) async throws {}
    func relocate(_ session: SessionInfo, to folder: URL) async throws -> SessionInfo { throw MockError.invalid("no") }

    func add(folder: URL, progress: @escaping @Sendable (OpenProgress) -> Void) async throws -> SessionInfo {
        opened.append(folder)
        let s = SessionInfo(name: folder.lastPathComponent, url: folder, photoCount: 0, createdAt: Date())
        sessions.append(s)
        return s
    }
}
