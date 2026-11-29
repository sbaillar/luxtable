import Foundation

/// The switches that exist for development, the tests and the scripts: `LT_SUPPORT_ROOT`
/// and `LT_LIBRARY_ROOT` (another support folder, preferences and sessions folder),
/// `--defaults-suite`, `--snapshot`, `--open`, `--import-card` and the `--bench…` modes.
///
/// A released app is built without them. The user gives Luxtable access to their photos,
/// their Photos library and the microphone; another program must not be able to start it
/// on a support folder, preferences or a photo folder of that program's choosing and use
/// that access. Debug builds have them, and so does a release build made with
/// `LT_DEV_TOOLS=1 scripts/build-app.sh` (scripts/screenshots.sh and the benchmark kit
/// need one; it is never the build that is released).
public enum DeveloperModes {
    @inlinable public static var isAvailable: Bool {
        #if DEBUG || LT_DEV_TOOLS
        true
        #else
        false
        #endif
    }

    /// Arguments that ask for one of them (plus anything starting with `--bench`).
    static let flags: Set<String> = ["--snapshot", "--defaults-suite", "--open", "--import-card"]

    /// Why a launch that asks for one of them stops in a build without them (nil: go on).
    /// It is said, never ignored: a script that counts on a scratch support folder must
    /// not get the user's own library instead.
    public static func refusal(arguments: [String], environment: [String: String],
                               available: Bool = isAvailable) -> String? {
        guard !available else { return nil }
        let asked = arguments.dropFirst().first { flags.contains($0) || $0.hasPrefix("--bench") }
            ?? ["LT_SUPPORT_ROOT", "LT_LIBRARY_ROOT"].first { LaunchEnvironment.value($0, in: environment)?.isEmpty == false }
        return asked.map { "\($0) needs a development build of Luxtable (LT_DEV_TOOLS=1 scripts/build-app.sh)" }
    }
}
