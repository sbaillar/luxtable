import Foundation
import Testing
@testable import LuxtableCore
@testable import LuxtableMac
@testable import LuxtableUI

/// Dev and screenshot runs never write the real Application Support folder
/// (a snapshot run had put its imports into the real global index).
@Suite struct AppPathsTests {
    @Test func supportFolderHonoursOverrideAndSnapshotRuns() {
        let real = AppPaths.support(environment: [:], arguments: ["Luxtable"])
        #expect(real.path.hasSuffix("Library/Application Support/Luxtable"))
        #expect(AppPaths.support(environment: ["LT_SUPPORT_ROOT": "/tmp/x"], arguments: ["--snapshot"]).path == "/tmp/x")
        let snap = AppPaths.support(environment: [:], arguments: ["Luxtable", "--snapshot", "o.png"])
        #expect(snap != real && snap.path.hasPrefix(FileManager.default.temporaryDirectory.path))
        #expect(AppPaths.support(environment: ["LT_SUPPORT_ROOT": ""], arguments: []) == real, "empty override ignored")
    }

    /// The app as released has no developer overrides: its support folder, preferences and
    /// sessions folder are the user's, whatever the environment or the arguments say.
    @MainActor @Test func aReleasedBuildIgnoresTheOverrides() {
        let real = AppPaths.support(environment: [:], arguments: ["Luxtable"])
        let env = ["LT_SUPPORT_ROOT": "/tmp/x", "LT_LIBRARY_ROOT": "/tmp/lib", "DS_SUPPORT_ROOT": "/tmp/y"]
        let args = ["Luxtable", "--snapshot", "o.png", "--defaults-suite", "com.apple.finder", "--open", "/tmp"]
        #expect(AppPaths.support(environment: env, arguments: args, developer: false) == real)
        #expect(AppModel.defaultsSuiteName(arguments: args, environment: env, developer: false) == nil)
        #expect(AppModel.defaults(arguments: args, environment: env, developer: false) === UserDefaults.standard)
        let folder = URL(fileURLWithPath: "/tmp/sessions")
        #expect(RustImportService.libraryRoot(sessionsFolder: folder, environment: env, arguments: args, developer: false) == folder)
        #expect(RustImportService.libraryRoot(sessionsFolder: folder, environment: env, arguments: [], developer: true).path == "/tmp/lib")
        #expect(RustImportService.libraryRoot(sessionsFolder: folder, environment: [:], arguments: args, developer: true)
            .path.hasSuffix("/Library"))
        #expect(RustImportService.libraryRoot(sessionsFolder: nil, environment: [:], arguments: [], developer: true)
            == RustImportService.picturesLibrary)
    }

    /// Asked for a developer mode, such a build says so and stops (main.swift): a script
    /// that counts on a scratch support folder never gets the user's library.
    @Test func aBuildWithoutDeveloperModesRefusesThem() {
        #expect(DeveloperModes.isAvailable, "the tests are a development build")
        #expect(DeveloperModes.refusal(arguments: ["Luxtable", "--snapshot", "o.png"], environment: [:]) == nil)
        for flag in ["--snapshot", "--defaults-suite", "--open", "--import-card", "--bench", "--bench-report", "--bench-new-mode"] {
            let why = DeveloperModes.refusal(arguments: ["Luxtable", flag, "x"], environment: [:], available: false)
            #expect(why?.hasPrefix(flag + " needs a development build") == true, "\(flag)")
        }
        #expect(DeveloperModes.refusal(arguments: ["Luxtable"], environment: ["LT_SUPPORT_ROOT": "/tmp/x"], available: false)?
            .hasPrefix("LT_SUPPORT_ROOT") == true)
        #expect(DeveloperModes.refusal(arguments: ["Luxtable"], environment: ["DS_LIBRARY_ROOT": "/tmp/x"], available: false)?
            .hasPrefix("LT_LIBRARY_ROOT") == true)
        // A plain launch, the sample window and the self-test go on.
        #expect(DeveloperModes.refusal(arguments: ["Luxtable"], environment: ["LT_SUPPORT_ROOT": ""], available: false) == nil)
        #expect(DeveloperModes.refusal(arguments: ["Luxtable", "--demo", "--samples"], environment: [:], available: false) == nil)
        #expect(DeveloperModes.refusal(arguments: ["--open", "--self-test"], environment: [:], available: false) == nil,
                "the program's own path is not an argument")
    }

    /// M4: which preferences domain a process uses. Only a plain run uses the user's.
    @MainActor @Test func defaultsSuiteIsPrivateForSnapshotDevAndExplicitRuns() {
        #expect(AppModel.defaultsSuiteName(arguments: ["Luxtable"], environment: [:]) == nil)
        #expect(AppModel.defaultsSuiteName(arguments: ["Luxtable", "--snapshot", "o.png"], environment: [:]) == AppModel.snapshotSuite)
        #expect(AppModel.defaultsSuiteName(arguments: ["D", "--defaults-suite", "x.y"], environment: ["LT_SUPPORT_ROOT": "/r"]) == "x.y")
        let a = AppModel.defaultsSuiteName(arguments: ["D", "--snapshot", "o.png"], environment: ["LT_SUPPORT_ROOT": "/a"])
        let b = AppModel.defaultsSuiteName(arguments: ["D"], environment: ["LT_SUPPORT_ROOT": "/b"])
        #expect(a == "/a/preferences" && b == "/b/preferences", "a plist inside each support root")
        #expect(AppModel.defaults(arguments: ["D"], environment: ["LT_SUPPORT_ROOT": "/a"]) !== UserDefaults.standard)
    }

    /// Under scripts/test-app.sh (LT_SUPPORT_ROOT set) nothing in the app writes the user's domain.
    @MainActor @Test func testProcessesUsePrivateDefaults() {
        guard let root = LaunchEnvironment.value("LT_SUPPORT_ROOT"), !root.isEmpty else { return }
        #expect(AppModel.usesPrivateDefaults)
        #expect(AppModel.appDefaults !== UserDefaults.standard)
        #expect(ToolLayout.shared.defaultsForTesting !== UserDefaults.standard)
    }

    @MainActor @Test func everyStateFileLivesUnderTheSupportFolder() {
        let base = AppPaths.support.path
        #expect(RustImportService.defaultGlobalIndex.path.hasPrefix(base))
        #expect(RustArchiveService.defaultLockDir.hasPrefix(base))
        #expect(RustSessionStore.defaultStoreBase.path.hasPrefix(base))
        #expect(PresetStore.defaultURL?.path.hasPrefix(base) == true)
    }
}
