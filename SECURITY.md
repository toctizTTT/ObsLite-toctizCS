# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through
[GitHub private vulnerability reporting](https://github.com/25Dark25/ObsLite/security/advisories/new).
**Do not open a public issue.**

Please include the obs-lite version (or commit), your Windows version or Linux distribution and
desktop, the steps to reproduce and what an attacker gains. obs-lite is maintained by one person on
a best-effort basis: the aim is a first answer in the advisory thread within 14 days, but there
is no guaranteed time for a fix.

## Supported versions

Only the latest release receives fixes.

## Scope

obs-lite is a local desktop application. On Windows it runs with the privileges of the user who
starts it. The portable zip needs no installation; the MSI installs for the current user under
`%LOCALAPPDATA%\Programs\obs-lite`, with a Start menu shortcut and an optional desktop shortcut.
When notifications are enabled, the app also registers its notification identity under `HKCU`.
While push-to-talk is set to a key alone (Ctrl, Alt, Shift or Caps Lock), Windows sends the app every key going
down or up (raw input); it looks only at that key and keeps nothing.

The optional start-up update check makes an HTTPS request to `api.github.com` for the latest
release (Settings › General turns it off). On Windows, *File › Check for updates…* also makes
that request when the user asks, independently of the start-up preference. The notice links to
the website. An installed copy also offers *Update now*: only when the user asks, it downloads the release's MSI from GitHub,
checks its SHA-256 against the digest in the API response, and runs it after Obs Lite closes.
The portable copy links to the download page instead.

It reads settings from `%APPDATA%\obs-lite\settings.json`, or a `settings.json` next to the
executable for a portable copy, and reads the update response. It writes MP4 and PNG files to
the folder chosen in Settings; *File › Export Settings* also writes settings to a user-chosen
file. At start-up it repairs the recordings named in `settings.json` that were cut short: it reads
and rewrites those files, and may shorten them.

The Linux Flatpak runs in a sandbox without network access. Its permissions are listed, with the
reason for each, in `packaging/flatpak/io.github._25Dark25.ObsLite.yml`: the display, the GPU,
the sound server (desktop audio and microphone), the *Videos* folder and the tray. The screen, the
webcam, global hotkeys and other folders go through desktop portals, which ask the user. It reads
its `settings.json`, repairs recordings cut short and writes MP4 and PNG files in the same way, and
reads the token the screen-sharing portal gives to restore the last choice.

In scope:

- Code in this repository and the release files published on its Releases page.
- A crafted `settings.json` that causes memory corruption or code execution.
- A crafted MP4 at the path of a recording to repair that causes memory corruption when it is repaired.
- Recording something other than the selected source, recording after *Stop Recording*, or
  writing recordings or settings anywhere other than the configured paths.
- Flatpak permissions broader than the ones listed in the manifest, or used for something else.
- Release files whose signature or checksum does not match, or problems in the CI workflows that
  could let someone alter a release build.

Out of scope:

- An attacker who can already run code as the same user or as an administrator: they can read
  recordings and settings directly.
- That recordings are unencrypted files containing whatever was on screen; that is what the program
  is for.
- Bugs in Windows, Linux desktops and their portals, Flatpak, GPU drivers or third-party crates,
  unless obs-lite uses them incorrectly. Report those upstream; tell us if obs-lite needs to update
  or work around them.

## Audit status

obs-lite has not been audited. Most of the code was written with an AI coding assistant and has had
no independent review. It uses `unsafe` Rust to call Windows APIs directly (Direct3D 11, Media
Foundation, COM and a few Win32 functions), all in `src/win/`; in the experimental macOS build,
Apple's frameworks (ScreenCaptureKit, VideoToolbox, AudioToolbox, AVFoundation, Core Audio, Core
Media, Core Video and Core Foundation) through the `objc2` crates, all in `src/mac/`, plus one
`fsync` call in `src/mp4.rs`; and, on Linux, a few C library calls: `getrusage`, `statvfs` and
`statfs` in `src/linux/sys.rs`, and the shared memory X11 screens are read through in
`src/linux/x11.rs`.

Automated checks, none of which replaces a review:

- Dependencies: RustSec advisories (vulnerable, unmaintained, unsound or yanked releases) and
  licenses with `cargo deny` on every pull request, and advisories again once a week. The crates
  only the macOS build uses are checked in a separate job, on pull requests only.
- Code: GitHub CodeQL static analysis of the Rust code, compiled for Windows and for Linux (not
  the macOS code), and of the workflows, on every pull request and once a week.
- The start-up repair of a recording (`src/mp4.rs`) is fuzzed with cargo-fuzz: on pull requests
  that change it and twenty minutes once a week (`fuzz/`).
- The CI workflows are linted with `zizmor`, and the repository is scored by
  [OpenSSF Scorecard](https://scorecard.dev/viewer/?uri=github.com/25Dark25/ObsLite).
