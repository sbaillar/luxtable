import Foundation

/// Who may sign a Luxtable release. An update is installed only when its code signature
/// satisfies the requirement of one of the signers compiled into the running copy
/// (`ReleaseSigners.accepted`). What the running copy itself is signed with plays no part,
/// so an ad-hoc or self-built copy accepts exactly the updates a released one does and
/// never one from an unknown signer.
public enum UpdateSigner: Equatable, Sendable {
    /// A self-signed certificate (no Apple team), by the hashes of its DER form. The code
    /// requirement language takes only SHA-1 certificate hashes (macOS's own designated
    /// requirement for such an app is the same test); the SHA-256 is the fingerprint
    /// docs/RELEASING.md publishes, and `scripts/release-signer.sh` checks a release
    /// against both.
    case certificate(sha1: String, sha256: String)
    /// An Apple Developer ID Application certificate of this team.
    case developerID(team: String)

    /// The code requirement (the language of `codesign -R`) a bundle signed by this signer
    /// satisfies. A Developer ID's names Apple's anchor and the Developer ID marker fields:
    /// a certificate that only claims the team, in its subject or in the signature's
    /// TeamIdentifier, doesn't pass.
    var requirement: String {
        switch self {
        case .certificate(let sha1, _): "certificate leaf = H\"\(sha1)\""
        case .developerID(let team):
            "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists"
                + " and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
                + " and certificate leaf[subject.OU] = \"\(team)\""
        }
    }
}

/// The signers of Luxtable's releases (docs/RELEASING.md, "The signing certificate").
/// `scripts/release-signer.sh` reads `current` from this file and `scripts/release.sh`
/// refuses to publish a build that isn't signed by it, so keep the declaration's shape.
///
/// Installed copies accept only what they were built with: change `current` only by the
/// rotation procedure in docs/RELEASING.md (the new signer ships as `next` first), or every
/// copy in use stops updating.
public enum ReleaseSigners {
    /// What releases are signed with: the self-signed "Luxtable Dev" certificate.
    public static let current = UpdateSigner.certificate(
        sha1: "3c35503f1b6808598f63c7213ad928cdb8101640",
        sha256: "a512eba88e762e5532b0f8a3a2421b01167ef5b1131b56d704c2ce06b3ae536b")

    /// The signer of coming releases while it is being introduced; nil otherwise.
    public static let next: UpdateSigner? = nil

    public static var accepted: [UpdateSigner] { [current, next].compactMap { $0 } }

    /// What an update of the app `identifier` must satisfy: that app, signed by one of
    /// `signers`. Without signers nothing satisfies it (it doesn't parse).
    static func requirement(identifier: String, signers: [UpdateSigner]) -> String {
        "identifier \"\(identifier)\" and (" + signers.map { "(\($0.requirement))" }.joined(separator: " or ") + ")"
    }
}
