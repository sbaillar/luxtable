# Security policy

## Reporting a vulnerability

Please report security problems privately, not in a public issue:

- through GitHub's private vulnerability reporting: the repository's **Security** tab ▸ **Report a vulnerability** ([direct link](https://github.com/sbaillar/luxtable/security/advisories/new)). Only the maintainers see the report.

Include what you found, how to reproduce it (a minimal file or session helps), the Luxtable version (Luxtable ▸ About Luxtable) and your macOS version. You'll get an acknowledgement within a week. Please give us a reasonable time to ship a fix before disclosing it.

## Scope

Luxtable reads untrusted files and manages irreplaceable ones, so these matter most:

- **File safety:** anything that can lose, corrupt or overwrite originals, sidecars, sessions or the archive (imports from cards, sidecar and session writes, archive and backup hand-off, moving and trashing).
- **Parsing untrusted input:** RAW, DNG, JPEG, HEIC and XMP files, Capture One sessions, presets, camera profiles and other files Luxtable opens.
- **Network use:** model downloads (each file is pinned by SHA-256) and the optional services you turn on yourself.

Supported versions: the latest release only.

## Checking that a copy is Luxtable's

Releases are signed with Luxtable's own certificate, not one issued by Apple. Its SHA-256 fingerprint is `a512eba88e762e5532b0f8a3a2421b01167ef5b1131b56d704c2ce06b3ae536b` (SHA-1 `3c35503f1b6808598f63c7213ad928cdb8101640`). To check an installed or downloaded copy:

```sh
codesign --verify --deep --strict \
  -R='identifier "app.luxtable.Luxtable" and certificate leaf = H"3c35503f1b6808598f63c7213ad928cdb8101640"' \
  /Applications/Luxtable.app && echo "signed by Luxtable's certificate"
```

The in-app updater installs an update only when it passes the same check. `docs/RELEASING.md` ("The signing certificate") has the details and how the certificate is replaced.
