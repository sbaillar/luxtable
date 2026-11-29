import Foundation
import LuxtableFFI

/// What opening a folder as a session would do, decided before anything is written.
///
/// Opening a folder in place writes Luxtable's data folder (`.lt/`) into it, lists every
/// photo in it and its subfolders, and remembers it as a session. That is right for a
/// folder of photos the user chose, and wrong for the home folder, a whole disk or a
/// hidden folder, which a stray drop or another program's `open` can hand over.
public enum FolderOpenCheck: Equatable, Sendable {
    /// Already a session: it has its data folder, or it is in the Sessions list (a card's
    /// or a network share's session is kept in the app's own store, not in the folder).
    case session
    /// Not a session yet: opening it makes it one.
    case new
    /// Never opened as a session.
    case refused

    /// `known`: the folders in the Sessions list. The disk questions are injected for tests.
    public static func of(_ folder: URL, known: [URL], home: URL = PlatformWorkspace.homeDirectory,
                          isVolumeRoot: (URL) -> Bool = FolderOpenCheck.isVolumeRoot,
                          canHoldSession: (URL) -> Bool = { (try? folderCanHoldSession(folder: $0.path)) == true },
                          hasData: (URL) -> Bool = { SessionDataFolder.exists(in: $0) }) -> FolderOpenCheck {
        let url = RecentFolders.canonical(folder)
        // Compared by path: a URL's trailing slash (a directory URL or not) is not a different folder.
        if hasData(url) || known.contains(where: { RecentFolders.canonical($0).path == url.path }) { return .session }
        if url.path == "/" || url.path == RecentFolders.canonical(home).path || url.lastPathComponent.hasPrefix(".") { return .refused }
        // A whole disk Luxtable would write to. A memory card's or a read-only disk's root
        // stays possible: nothing is written there, and nothing of it is archived.
        if isVolumeRoot(url), canHoldSession(url) { return .refused }
        return .new
    }

    public static func isVolumeRoot(_ folder: URL) -> Bool {
        guard let root = try? folder.resourceValues(forKeys: [.volumeURLKey]).volume else { return false }
        return root.standardizedFileURL.path == folder.standardizedFileURL.path
    }

    /// What the app says when it refuses `folder`.
    public static func refusal(_ folder: URL) -> String {
        String(localized: "“\(folder.lastPathComponent)” can’t be opened as a session: choose a folder of photos, not your home folder, a whole disk or a hidden folder.")
    }
}

/// The question before a folder that isn't a session yet becomes one (a drop, the Finder).
public struct OpenFolderAlert: Equatable, Sendable {
    public var title: String
    public var message: String
    /// The confirming button (Cancel is the default).
    public static let confirm = String(localized: "Open as Session")

    /// `file`: the file the user dropped or opened, when the folder is only where it is.
    public init(folder: URL, file: URL? = nil) {
        title = String(localized: "Open “\(folder.lastPathComponent)” as a session?")
        let what = String(localized: "Luxtable lists the photos in this folder and its subfolders, and keeps its ratings and edits in a hidden folder named .lt inside it. Your photos are not changed.")
        message = file.map {
            String(localized: "“\($0.lastPathComponent)” is in this folder, and Luxtable opens whole folders.") + " " + what
        } ?? what
    }
}
