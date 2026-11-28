# Install and first run

## Requirements

- A Mac with Apple silicon, running macOS 26 or later.
- To build it: the Xcode Command Line Tools (Swift 6.2) and Rust 1.90 or newer. Xcode itself isn't needed.

## Install with Homebrew

If you use [Homebrew](https://brew.sh), run this in Terminal:

```sh
brew install --cask sbaillar/luxtable/luxtable
```

Type the full name, `sbaillar/luxtable/luxtable`: it tells Homebrew to trust this one package from Luxtable's tap. Homebrew checks the download against its SHA-256 before installing it.

## Download

Or download `Luxtable-X.Y.Z-macos-arm64.dmg` from the project's GitHub releases, open it and drag Luxtable.app onto the Applications folder in its window.

## The first launch

The app is self-signed (Luxtable's own certificate) and not notarised by Apple, so macOS blocks it the first time, however you installed it. Open Luxtable once, then go to System Settings ▸ Privacy & Security and choose **Open Anyway**. From then on Luxtable keeps itself up to date (see [Updates](#updates)).

## Build from source

You can also build Luxtable from its source code. In Terminal:

```sh
git clone https://github.com/sbaillar/luxtable.git
cd luxtable
LT_SKIP_MODELS=1 scripts/build-app.sh --run
```

This builds `dist/Luxtable.app` and opens it. You can then copy it to your Applications folder.

- `LT_SKIP_MODELS=1` builds faster by leaving out the AI Denoise model (building it needs Python 3.13 and a download). Without it, AI Denoise shows as unavailable. Leave the variable out for a full build.
- `scripts/make-signing-identity.sh` creates a local signing identity once, so macOS remembers the permissions you give Luxtable across rebuilds.

## Try it without your photos

On the first run, click **Try with Sample Photos** on the welcome screen. A second Luxtable window opens in demo mode: sample sessions of synthetic photos, with simulated imports and archiving. It has its own settings and never reads or changes your own files, so try anything there and quit it when you're done. From Terminal, the same demo mode is:

```sh
dist/Luxtable.app/Contents/MacOS/Luxtable --demo
```

Every screenshot in this guide was taken in demo mode.

## First run

The first time Luxtable opens, a short setup sheet walks you through a few steps. **Skip for Now** keeps the defaults, and everything can be changed later in Settings (`⌘,`).

1. **Welcome:** what Luxtable does.
2. **What did you use before?** Choose Luxtable, Lightroom Classic or Capture One. This only moves panels, keyboard shortcuts and a few names to where your hands expect them (Settings ▸ Familiar). If you are new to photo editing, choose **Nothing yet: I'm new to photo editing** to start in [Simple mode](06-develop.md#simple-mode): an Auto button, looks and a few easy sliders.
3. **Where should sessions live?** The folder where new sessions are created. Pick your fastest disk.
4. **Archive (optional):** tick **Archive sessions automatically** and choose a folder (for example on a NAS) that sessions are copied to in the background. It stays off until you turn it on.

### Getting Started tour

When the setup sheet closes, a short tour of the main window starts (the sample-photos window shows it once too). Each card dims the window, lights one part and says what it does: the filmstrip and the rating, pick and reject keys, the viewer's zoom and Before/After, the tool panel (or the Simple panel in Simple mode), Crop and its ratios, bringing photos in from a card, the Photos library or an iPhone, and Export and Share. Press `→` or Return for the next card, `←` to go back and Esc to skip. The last card has buttons to import a card, open a folder or try the sample photos. **Help ▸ Getting Started** shows the tour again at any time.

## Language

Luxtable is available in English, German (Deutsch), French (Français), Spanish (Español), Japanese (日本語) and Simplified Chinese (简体中文). It follows the language order in **System Settings ▸ General ▸ Language & Region**. To use a different language for Luxtable only, add it under **Applications** in the same pane (click **+**, choose Luxtable and the language), then quit and reopen Luxtable. Photo names, keywords, folder names and anything you type stay as they are.

## Permissions

macOS asks before Luxtable can read removable volumes, network volumes or folders such as Pictures. Allow these for the drives you keep photos on. Voice commands ask for microphone and speech recognition access the first time you turn them on.

## The RAW helper

Luxtable's own decoders read DNG (including iPhone ProRAW), Sony ARW, Canon CR2, Nikon NEF and Pentax PEF. Most other RAW formats, and the camera data that ARW, NEF and CR2 files need to develop, come from the optional **RAW helper**, a separate program you install only if you need it. Without it, those photos import and cull from their embedded previews, and HDR and panorama merges aren't available.

Open **Settings ▸ RAW ▸ Download RAW Helper**, or click **Get RAW Helper** on a photo that needs it. Luxtable checks the download against the fingerprint built into the app before it installs it, and checks the installed helper against it again every time it starts: a helper that was changed or replaced is not used, and Settings ▸ RAW says so (download it again there). **Remove RAW Helper**, in the same place, takes it out again.

## Updates

Luxtable looks for a new version shortly after it starts and then about once a day. When there is one, a small notice says so; it never interrupts you with a dialog in the middle of culling. **Luxtable ▸ Check for Updates…** checks straight away.

- The update sheet shows what's new, version by version when you skipped some. **Download & Restart** downloads the update, checks it, quits the normal way (pending changes are saved first) and reopens on the session and photo you were on, with the same selection, view and tool tab.
- **Download** installs it the next time you quit, **Later** reminds you another time, and **Skip This Version** stops the reminders for that version.
- The version it replaces is kept in Luxtable's Application Support folder, in **Previous Version** (only the last one), so you can go back by dragging it to Applications.
- The first time a new version opens, it says what changed since the version you last ran, whether you updated in Luxtable or installed the new version yourself. **Help ▸ What's New…** shows the notes of your version and the few before it at any time.

**Settings ▸ Updates** turns **Check for updates automatically** off, and has **Include beta versions**: betas are early builds of the next version, for trying new features before they're released, and may have bugs. Once that version is released, you are offered the release. The check sends only the app's version to GitHub. With automatic checks off, Luxtable doesn't ask GitHub when it opens either, so after a version you installed yourself it doesn't say what changed: use **Help ▸ What's New…**.
