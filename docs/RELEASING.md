# Releasing

## Version and tag

`scripts/release.sh [patch|minor|major|beta] notes.md` bumps `version` in `Cargo.toml`, commits, tags `vX.Y.Z` and pushes `main` and the tag atomically. Then it builds the app and publishes it on GitHub with `notes.md` as the release's body (see below). Before it changes anything it checks the notes file, that `gh` is signed in, that the tree has no modified and no untracked files (the build takes sources, plug-ins and resources by folder, tracked or not; the notes file itself may lie in the tree), and that the keychain has a valid identity for the release signer (`scripts/release-signer.sh identity`, see [The signing certificate](#the-signing-certificate)). The tag is signed when git has a signing key (`user.signingkey`; `git tag -v vX.Y.Z` then shows who tagged), and a plain annotated tag otherwise. Enable the pre-push hook that enforces the version bump with `git config core.hooksPath scripts/hooks`.

If the push fails, the commit and tag stay local. Run `scripts/release.sh` again: it sees the unpushed tag and pushes that release without bumping. To abandon it: `git tag -d vX.Y.Z && git reset --hard HEAD~1`. If publishing fails after the push, run it again too: it sees the pushed tag at `HEAD` with no GitHub release and publishes that one.

Betas: `scripts/release.sh beta` makes `X.Y.(Z+1)-beta.1` from a release and `-beta.(N+1)` from a beta; `scripts/release.sh patch` after a beta releases that version (`0.1.19-beta.2` → `0.1.19`). The version goes into `CFBundleShortVersionString` as is (`0.1.19-beta.1`), which is what the in-app updater compares. No other pre-release form (`-rc1`) is supported.

## Publishing on GitHub (what the in-app updater reads)

Luxtable checks `GET https://api.github.com/repos/sbaillar/luxtable/releases` (automatically about once a day, and from Luxtable ▸ Check for Updates… or Settings ▸ Updates). A release is an update only if all of this holds; anything else (drafts, the RAW helper's `rawler-helper-N` releases) is ignored:

- The tag is `v<version>`, exactly the version in `Cargo.toml` (`v0.1.19`, `v0.1.19-beta.1`).
- It has the asset `Luxtable-<version>-macos-arm64.zip`, made with `ditto -c -k --keepParent` from the app `scripts/build-app.sh` built at that tag. GitHub's asset `digest` (SHA-256) must be present: the app checks the download against it and the size. That only says the file arrived whole (the digest comes from the same place as the file). What makes it trusted is its code signature: the app unpacks the zip into a folder only the user can open (`Updates` in the support folder, mode 0700), and before anything in it is read as a bundle, loaded or run, `codesign --verify --deep --strict` must pass and the signature must satisfy the code requirement of a release signer compiled into the running copy (`ReleaseSigners`, see [The signing certificate](#the-signing-certificate)): this app's identifier, signed by that certificate (or, for a Developer ID, Apple's anchor and marker fields with that team, never a team name alone). What the running copy is signed with plays no part, so an ad-hoc or self-built copy accepts exactly the same updates and never one by an unknown signer. Then the app checks the bundle identifier and that `CFBundleShortVersionString` is the tag's version. Its download URL must be https on github.com. Any failure installs nothing. A release by a signer the running copy wasn't built with can't update it: users install it by hand once.
- The body starts with a `## What's new` section of bullets (then `## Install`). Those bullets are the short release notes the app shows, as plain text (bold, code and links are flattened), grouped by version, newest first: in the update sheet (every release after the running version up to the offered one, so a user who skipped versions sees them all), once after updating (every release since the version that ran last, whether the update came from the app, a disk image or Homebrew; fetched at launch only when automatic checks are on, otherwise the notes an in-app update saved), and in Help ▸ What's New… (the running version and the four releases before it). Betas are listed only on the beta channel (apart from the version offered or running). Without that heading it shows the body's first ten lines; a release with an empty body is left out of the lists.

Each release also has `Luxtable-<version>-macos-arm64.dmg`, the installer people download by hand: a window with Luxtable.app and an arrow to the Applications folder. `scripts/make-dmg.sh` makes it from `dist/Luxtable.app` (Finder lays out the window, so it runs in a logged-in session and the first run asks to let the terminal control Finder). The updater ignores it. Link the disk image in the notes' `## Install` section.

After publishing, `scripts/update-cask.sh` points the Homebrew tap (`sbaillar/homebrew-luxtable`, its `Casks/luxtable.rb`) at the new disk image and its SHA-256, so `brew install --cask sbaillar/luxtable/luxtable` installs it; betas are skipped. The full name is how Homebrew 6 and later install from a third-party tap: it trusts that one cask and nothing else in the tap ([Tap Trust](https://docs.brew.sh/Tap-Trust)). The tap's own CI runs `brew style` and `brew audit` on every change. A failure there only warns: run it again by hand. The tap is a separate repository because the checksum exists only after the release commit is pushed.

`scripts/release.sh` does all of this. It removes `dist/Luxtable.app` and builds with `scripts/build-app.sh` at the tag (so nothing an earlier build left in the bundle is signed into the release), checks that the app's version is the tag's and that it is signed by the release signer (`scripts/release-signer.sh check`: an ad-hoc build, or one signed by anything else, is not published), zips it and makes the disk image in `dist/`, and runs `gh release create --verify-tag` with both (`--prerelease` for a beta). By hand, it is:

```sh
V=0.1.19                                # the version it tagged
rm -rf dist/Luxtable.app && scripts/build-app.sh
scripts/release-signer.sh check dist/Luxtable.app
ditto -c -k --keepParent dist/Luxtable.app "dist/Luxtable-$V-macos-arm64.zip"
scripts/make-dmg.sh
gh release create "v$V" "dist/Luxtable-$V-macos-arm64.dmg" "dist/Luxtable-$V-macos-arm64.zip" \
  --title "Luxtable $V" --notes-file notes.md
```

**Releases are immutable** (repository Settings ▸ General ▸ Releases ▸ Enable release immutability, turned on after 0.5.4): once a release is published, its files and its tag can't be changed or deleted, and GitHub signs an attestation for it. Anyone can check one with `gh release verify v$V -R sbaillar/luxtable` and a downloaded file with `gh release verify-asset v$V <file> -R sbaillar/luxtable`. So attach every file in the one `gh release create` call, as above (it uploads to a draft and then publishes): `gh release upload` to a published release fails. A release that went out wrong is fixed with a new version, never by editing it. 0.5.4 and earlier were published before this and have no attestation.

**A beta** is the same with a `-beta.N` version and tag, published with `gh release create … --prerelease`. Only users who turned on Settings ▸ Updates ▸ Include beta versions are offered it. Versions compare by semver, so `0.1.19-beta.1` < `0.1.19-beta.2` < `0.1.19`: beta testers move on to the release once it is out, and users on the stable channel never see a beta. Never replace a published release's zip: publish a new version instead.

The update installs when the app quits, or at once with Download & Restart. A small relauncher waits for the app to exit, moves the new bundle next to the old one (a copy when it is on another volume), checks that copy again (the same signature and signer check, and the version: the verified update may have waited in the support folder for days, and anything else found there is removed, not installed), swaps the two with renames in that folder, then moves the old bundle to `~/Library/Application Support/Luxtable/Previous Version/` (one kept, replaced by the next update; if it can't go there it stays next to the new one, hidden) and, after Download & Restart, reopens it. Either way the next launch opens the session and photo the user was on. If the swap fails, the old bundle is put back. When the app's folder isn't writable, the new app is shown in Finder to install by hand.


## The RAW helper

`luxtable-rawler` is published as its own release, `rawler-helper-N`, with one asset, `luxtable-rawler-macos-arm64`, built by `scripts/build-rawler-helper.sh` (which prints its SHA-256 and size). `RawlerHelper.release` in the app pins the URL, the hash and the size, so a new helper is a new tag and a new pin, never a replaced asset. The current one is `rawler-helper-2`, the first under the new name (`rawler-helper-1`, the old name, isn't used any more). Upload exactly the file the script built and pinned:

```sh
scripts/build-rawler-helper.sh          # dist/rawler-helper/luxtable-rawler-macos-arm64, its sha256 and size
gh release create rawler-helper-2 dist/rawler-helper/luxtable-rawler-macos-arm64 dist/rawler-helper/README.md \
  --title "RAW helper 2" --notes "luxtable-rawler: the optional RAW helper (LGPL-2.1, crates/lt-rawler/README.md)."
```

`CFBundleVersion` is `git rev-list --count HEAD`, so build distributable apps from a full clone (`fetch-depth: 0` in CI), and note that a fresh-history repository restarts the count.

## Builds and signing

| Mode | How | Result |
|---|---|---|
| Development | `scripts/build-app.sh` | Signed with the local `Luxtable Dev` identity when it is valid (`security find-identity -v`), else ad hoc. Releases are built this way too, and `scripts/release.sh` refuses the result unless it is signed by the release signer. |
| Distribution (opt-in) | `LT_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)" scripts/build-app.sh` | Hardened Runtime, secure timestamp, `app/Resources/Luxtable.entitlements`. |
| Notarized (opt-in) | add `LT_NOTARY_PROFILE=<profile>` | Submits with `notarytool --wait`, staples the ticket, runs `spctl --assess`; `scripts/make-dmg.sh` does the same for the disk image. |

Create the notary profile once, interactively, with `xcrun notarytool store-credentials <profile>`; the credentials live in your keychain, never in the repository or the environment.

**Not tested end to end.** The distribution path needs a paid Apple Developer account, which the automated gates don't have. Everything up to the `codesign` call is exercised by the normal build; the Hardened Runtime launch, the voice feature (microphone entitlement) and notarization still need a first run by the account owner. The app is deliberately not sandboxed (it runs rsync, hdiutil and diskutil and reads folders the user picks); the entitlements file explains each entry.

### The signing certificate

Releases are signed with the maintainer's self-signed `Luxtable Dev` certificate (`scripts/make-signing-identity.sh`). It is not issued by Apple, so what identifies a genuine Luxtable is this one certificate:

| | |
|---|---|
| SHA-256 | `a512eba88e762e5532b0f8a3a2421b01167ef5b1131b56d704c2ce06b3ae536b` |
| SHA-1 | `3c35503f1b6808598f63c7213ad928cdb8101640` |
| Expires | 24 October 2028 |

Anyone can check a copy against it:

```sh
codesign --verify --deep --strict \
  -R='identifier "app.luxtable.Luxtable" and certificate leaf = H"3c35503f1b6808598f63c7213ad928cdb8101640"' \
  /Applications/Luxtable.app && echo "signed by Luxtable's certificate"
codesign -d --extract-certificates=/tmp/luxtable-cert /Applications/Luxtable.app && shasum -a 256 /tmp/luxtable-cert0
```

(The code requirement language takes only SHA-1 certificate hashes; it is the same test as macOS's own designated requirement for the app. The second command prints the SHA-256.)

The same certificate is pinned in `app/Sources/LuxtableMac/Updates/ReleaseSigners.swift` as `ReleaseSigners.current`. Two things read it:

- **The app**: an update is installed only if its signature satisfies the requirement of `current` or of `next` (below). A copy accepts the signers it was built with and no others, for as long as it is in use.
- **`scripts/release-signer.sh`**, for `scripts/release.sh`: `identity` (before anything is tagged) fails when the keychain has no valid identity for `current`; `check <app>` (before publishing) fails unless the build satisfies the same requirement and, for a certificate, has that SHA-256. It also warns when the certificate expires within 180 days.

So a release that installed copies would refuse can't be published by accident, and `ReleaseSigners.current` must never simply be changed: `UpdaterTests.theReleaseSignerIsTheOneInstalledCopiesWereBuiltWith` fails when it is, as a reminder of the procedure below.

The private key stays in the maintainer's login keychain; `codesign` alone may use it without asking. There is no revocation for a self-signed certificate: if the key leaks, replace the certificate at once (below), which protects every copy that has updated past the switch, and say so in the release notes.

#### Replacing the certificate

macOS doesn't offer an expired identity for signing (`security find-identity -v` leaves it out, so `scripts/build-app.sh` doesn't pick it and `scripts/release.sh` stops), and old copies only accept what they were built with. So the new signer has to reach users in releases still signed by the old one. Start at least six months before the expiry date above (or at once after a leak):

1. Make the new identity next to the current one: `scripts/make-signing-identity.sh "Luxtable Release 2028"` (any name but `Luxtable Dev`). It prints the certificate's SHA-1, SHA-256 and expiry date.
2. Set `ReleaseSigners.next = .certificate(sha1: "…", sha256: "…")`, extend the test named above, add the new fingerprints to this page, and release as usual. That release is still signed by the current certificate; every copy from it on accepts both.
3. Keep releasing with the current certificate for a while. A copy learns the next signer only by updating to one of these releases: a copy that skips them all can't follow the switch and needs the disk image once.
4. Switch: make the new signer `current`, set `next` to `nil`, update the test and the table above, and release with `LT_SIGN_IDENTITY="Luxtable Release 2028" scripts/release.sh notes.md`. `scripts/release.sh` checks that the build is signed by the new `current`. (`LT_SIGN_IDENTITY` adds a secure timestamp to the signature, so the build needs the network.)
5. In that release's notes: copies older than the release of step 2 install the disk image once, and macOS asks for the privacy permissions again once (they are tied to the certificate).
6. When no release is signed with the old identity any more, delete it from the keychain.

Moving to a Developer ID is the same procedure with `.developerID(team: "<TEAMID>")` as the next signer.

### Switching releases to Developer ID

1. In the Apple Developer account, create a **Developer ID Application** certificate (Certificates, IDs & Profiles ▸ +) and install it in the login keychain; `security find-identity -v -p codesigning` lists its full name.
2. Create an app-specific password at account.apple.com, then store the notary profile once: `xcrun notarytool store-credentials luxtable --apple-id <id> --team-id <TEAMID>`.
3. Release with both set: `LT_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)" LT_NOTARY_PROFILE=luxtable scripts/release.sh …`. The app, the zip the updater downloads and the disk image are all notarized.
4. The updater accepts an update only from the signers the running copy was built with (`ReleaseSigners`), so today's copies refuse a Developer ID build. Follow [Replacing the certificate](#replacing-the-certificate) with `ReleaseSigners.next = .developerID(team: "<TEAMID>")`: ship self-signed releases that carry it, then make it `current` for the first Developer ID release. Copies that have it move to Developer ID through Check for Updates; older copies need the disk image once: say so in the notes.
5. Replace the "self-signed, not notarized" wording in `README.md`, `docs/user-guide/01-install.md` and the release notes.

## What every build checks

`scripts/ffi.sh` maps the home directory, the cargo registry and the repository root to neutral prefixes (`--remap-path-prefix`), `build-app.sh` strips debug info from the bundled binary, and the build fails if `strings` still finds the builder's `$HOME` in it.

## CI

`.github/workflows/ci.yml` pins actions by commit SHA and the Rust toolchain by version (`RUST_TOOLCHAIN`), builds with `--locked`, and runs `cargo deny check advisories` weekly as well as on push. Raise the toolchain and the action SHAs deliberately, together with `rust-version` in `Cargo.toml`.
