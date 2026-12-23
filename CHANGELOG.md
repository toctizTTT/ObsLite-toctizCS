# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.0] - 2026-12-23

The first stable release. Before it, all the code was gone through part by part, only to look for
faults; most of the fixes below come from that.

### Added

- *Settings › Output › Audio Tracks*: each audio source on its own track, for editing, besides
  the mix. Desktop Audio, Mic/Aux and the application, those in use, each at its volume, then
  the mix as the last track, which is what players play (Windows' players take the last track,
  most others the one marked as the default). Off by default; with it on, each extra track is
  another AAC encoder: about 9 MB more memory each on Windows, and no CPU difference measured.
  The replay buffer keeps every track too. Thanks to @jaspengomez for asking (#308).

### Changed

- When the replay buffer stops by itself (the game crashed or closed its window, the encoder
  failed), what it had is kept, and *Save Replay* still saves it: until it is saved, the replay
  buffer is started again or Obs Lite closes. The last seconds before a crash were lost.

### Fixed

#### On every system

- *Start Recording* and *Start Replay Buffer* pressed (by hotkey or in the tray menu) while the
  last recording was still being saved did nothing and said nothing. The status bar now says to
  wait until it is saved, and the tray menu greys them out meanwhile.
- With *Show notifications* on, a notification now also says when a recording, a replay or a
  screenshot could not be saved, and when the replay buffer stopped by itself; before, only the
  status bar did, out of sight during a game. On Windows, a hotkey that could not do what it was
  pressed for (no source, an empty replay buffer) shows why in its small notice.
- A microphone, desktop audio, the application's audio or a webcam that fails during a recording or
  the replay buffer (it was unplugged, say) is tried again every 5 seconds and comes back in the
  same recording. It stayed out until the recording and the replay buffer were both stopped.
- When a sound fails during a recording or the replay buffer, and when it is back, the status bar
  says so, and a notification if they are on. The recording was saved as if nothing had happened.
- A recording that ended because the capture failed (the screen was rotated, the graphics driver
  restarted) says why together with where it was saved; the reason was gone as soon as it was saved.
- With *Show notifications* on, something chosen in the tray menu that could not be done says why in
  a notification, not only in the window, which may be out of sight.
- A display chosen as the source stays chosen when its capture breaks off while nothing is being
  recorded (the screen was rotated, the graphics driver restarted). The source was lost, and a
  hotkey pressed later in a game recorded nothing.
- A display chosen as the source is chosen again at the next start after its resolution or
  rotation changed. The first display was taken instead, and the region was forgotten.
- *Start Recording* pressed just after a game closed its window to change between full screen and
  a window records the new one, or says that the source is gone, instead of saying it started and
  recording nothing.
- Starting Obs Lite once without the chosen source (its window not open yet, a monitor not plugged
  in) no longer forgets the region drawn on it: it is back with the source.
- When the recorded window closes, a window of another program that has the same name is no longer
  taken for its new one.
- A region still being drawn when a recording or the replay buffer starts is called off. It was
  shown on the preview as if it were recorded, but the file had the whole source.
- The error of a recording that could not be saved no longer disappears from the status bar when a
  replay is saved at the same moment, or two seconds later when the recorded window was closed.
- Pausing a recording while the encoder was behind (a game taking the whole graphics card) and
  resuming once it had caught up no longer leaves the sound late for the rest of the file, a
  little more with each such pause.
- A recording whose conversion to a regular MP4 was cut by a power cut is repaired safely at the
  next start. If the power went just after the new index was written but before it was on the
  disk, the repair kept that index even with parts of it lost, and made the file unplayable; it
  now makes the index again from the recording itself, without the half second that was cut short
  at its end. The repair also works on network drives
  that do not support file locks, where it failed before.
- A power cut a few seconds after a recording was said to be saved can no longer leave a file
  that some players refuse and that nothing repairs: the last step of making it a regular MP4 is
  now one small write, already on the disk when the status bar says so. It was one write for every
  half second recorded, left for the system to write down later.
- A microphone or sound card whose clock is a little slower or faster than the PC's (they are never
  quite the same) no longer leaves a gap or a cut of about 10 ms every few minutes: the sound is
  stretched or squeezed by 0.2 % for a moment instead, which is not heard.
- On Linux and macOS, sound no longer has short gaps as it starts: it comes in bursts of 20 ms, and
  only 10 ms were kept in hand between them. It is 30 ms now, so it is recorded up to 20 ms later.
- On Windows and macOS, a drive that stops for a moment (a disk that has to spin up, a network share)
  no longer leaves a gap in the sound or freezes the window: up to ten seconds of recording wait for
  it in memory.
- Every recording cut short is repaired at the next start, not only the last one, in the
  background: a slow or network drive no longer keeps the window from opening. A repair that Obs
  Lite was closed in the middle of is done again at the next start, once.
- A recording that filled the 4 GB a file can have on a FAT32 drive is no longer tried to be made a
  regular MP4 at every start: its index does not fit. It plays as it is.
- The replay buffer started during a recording now starts filling at once. It waited for the
  encoder's next keyframe, so *Save Replay* said it was still empty for up to a few seconds, and
  for good with an encoder that only makes the keyframes asked for.
- A recording that could not be made a regular MP4 when it stopped (another program holding the
  file, a disk too full for its index) is no longer reported as saved: the status bar says what
  happened and where the file is, and it is converted at the next start. It always played, but
  some editors do not open a fragmented MP4.
- When writing a recording or a replay fails partway (a full disk), what was written is made a
  regular MP4 at once when it can be, and the error says where the file is. A recording that
  could not be repaired at start-up because its disk was still full or its drive not plugged in
  is tried again at the next start instead of being forgotten, also when Windows is shut down
  with Obs Lite open.
- Sound that starts after silence (desktop audio sends nothing while nothing plays), and every
  input at the start of a recording, no longer has short gaps of silence inside it for up to a
  quarter of a second, heard as crackling: each input now waits until it has a little sound in
  hand (10 ms on Windows, 30 ms on Linux and macOS) before it is mixed. Nor does it lose a piece of
  up to 10 ms, heard as a click, one or two seconds after it starts.
- An application whose audio is captured on its own keeps its channel in the recording when it was
  closed to the notification area or is on another virtual desktop as the recording starts. It was
  dropped, and its sound went into desktop audio, at that volume, or nowhere with desktop audio
  off. Nor does a second copy of the same program take its place any more.
- A microphone or output chosen in Settings and unplugged while Obs Lite runs no longer leaves
  the next recording without that sound: the default device is used until it is back. A chosen
  device plugged in while Obs Lite runs is used from the next recording, without opening
  Settings first. On Windows, one audio device that cannot be read (unplugged at that moment, or
  whose driver gives no name) no longer hides all the others from the list.
- A region 16 to 33 pixels wide or high is recorded 34 wide or high. It could not be recorded: with
  a side of 32 or less Windows' own encoder refuses it, and graphics cards refuse the smallest. A
  narrow region is no longer scaled down below that either: it keeps its size.
- With the interface in Chinese, a display was chosen instead of the saved window when that window
  was not open at the start, and saved in its place; and a display turned or set to another
  resolution was not found again.
- A display chosen as the source is found again after the interface language changed while it was
  disconnected, and a window after it changed while the window was on another virtual desktop.
- The window, the hotkeys and *Stop Recording* no longer hang while recording to a network drive
  that stops answering: the free space was asked for every 5 seconds, and waited for.
- A region drawn on the preview starts where the mouse was pressed. It started some pixels further
  in, more the faster the drag.
- *Show Recordings* opens the recordings' folder also before anything has been saved in it, and
  says so if it cannot be used (a drive that is not connected). Windows opened *Documents* instead,
  and also for a path typed with "/", as *Show in folder* did.
- Enlarging the webcam past the height of the picture no longer makes it slide aside.
- The message that a source is no longer available goes once another one is chosen.
- *Export Settings* is off during a recording or the replay buffer: while its dialog was open no
  hotkey worked, not even *Stop Recording*.
- *Minimize to the system tray* is no longer offered on Linux and macOS, where it did nothing.
- Choosing a hotkey with Ctrl+Q in *Settings* closed Obs Lite and lost the changes not yet saved,
  and with Ctrl+0, Ctrl+- or Ctrl+= the size of the window's contents changed.

#### Windows

- On Windows, when the default audio device is unplugged or changes format during a recording, the
  new one is opened at once instead of after a second of silence.
- On Windows, when the graphics driver cannot convert the video for the encoder (no proper
  driver, or a card too old to have one for Windows 10 or 11), the status bar now says "the
  graphics driver cannot convert the video" before the error code, instead of only "Unspecified
  error (0x80004005)". Thanks to @Modi02873 for reporting it.
- On Windows, errors with a cause you can fix now say it, with the error code after: when
  Windows' privacy settings block the microphone or the camera, where to allow it; a camera or
  audio device another app is using, or that was unplugged; and a screen that too many apps are
  capturing at once. Before, only Windows' own text was shown, such as "Access is denied.
  (0x80070005)".
- Window Capture on Windows 11 24H2 and later gets as many pictures a second as are recorded on
  screens whose refresh rate is not a multiple of it. At 60 fps on a 144 Hz screen it got 48, and
  the recording repeated the rest, so motion was not smooth (37 on a 75 Hz screen, 55 on 165 Hz).
- Starting a recording or the replay buffer right after turning the replay buffer off (two hotkeys
  in a row) no longer gives both the same hardware encoder on Windows. The one turned off could end
  the new recording after its first moments. The same after an encoder that hung: the next recording
  got it again.
- Windows: while a game keeps the graphics card so busy that a picture takes more than about
  50 ms to be converted, the recording shows the last picture for longer. It could show an older
  or a half-drawn one for a moment.
- Windows: a display chosen as the source that is disconnected for a while (a DisplayPort monitor
  switched off or asleep, a dock, a KVM switch) is the source again once it is back, with its
  region. The source was lost for good, and a hotkey pressed later in a game recorded nothing.
- Windows: while recording, the preview shows the last picture of a change that ended (a menu
  closed, a slide after its transition). When it came less than a fifth of a second after the one
  before, it stayed out until the window changed again. The recording was right.
- Windows: the preview of a window, or of a rotated screen, goes on after the graphics driver
  restarts, as that of other screens does. It stayed on its last picture.
- Windows: *Display Capture* started just as a game goes full screen, or while Windows asks for
  permission, tries the screen again for a moment instead of going at once to the capture that
  shows a game in exclusive full screen as one frozen picture, for the whole recording.
- Obs Lite starts on the N and KN editions of Windows, which come without Media Foundation: Windows
  said that MFPlat.DLL was not found. Recording there says that the Media Feature Pack has to be
  installed, and where.
- A recording path typed with a space at its end can be recorded to on Windows.

#### Linux

- On Linux, a replay buffer left on for more than about 107 hours in a row no longer loses all its
  sound from then on.
- On Linux, stopping the screen sharing from the desktop during a recording or the replay buffer no
  longer makes Obs Lite ask for it again, or take it up again by itself, once that ended.
- On Linux, saving a long replay to a slow drive no longer stops after a minute with the file cut
  short: it goes on for as long as the file is being written.
- Linux, on Wayland (GNOME, KDE Plasma, Sway): the recording gets every new picture of the screen.
  Its rate was fixed by the time between the first two pictures: when nothing moved as it started,
  down to one picture a second for the whole recording. A change just before the screen goes still
  is no longer recorded up to a second late.
- Linux with a graphics card that encodes (VA-API), on the same desktops: the recording no longer
  ends in an error or in garbage after its first pictures.
- Linux, on Wayland: a single window chosen on GNOME is recorded, previewed and taken in
  screenshots on its own. It was a small part of a picture as big as its screen, black around it.
- Linux, on Wayland: stopping the sharing from the desktop's own indicator ends the recording with
  what was recorded and leaves no source selected. Obs Lite took it for a failure and shared the
  same screen or window again.
- Linux, on Sway: a rotated screen is recorded upright.
- Linux, on Wayland: choosing the screen or window works again after its saved choice was damaged
  (by a power cut, say). Until the source was added again, every start ended in an error.
- Linux, on KDE Plasma: Push-to-Talk works every time it is held. Mic/Aux was heard the first time
  only. On Hyprland, a second press in the same second was lost, and Push-to-Talk was always turned
  off.
- Linux: global hotkeys work again after xdg-desktop-portal restarts (an update, a crash), and the
  status bar says when the desktop takes them away. They stopped without a word, with Mic/Aux
  silent if Push-to-Talk was set.
- Linux, *Display Capture* on X11: a screen whose resolution or place changes during a recording
  goes on being recorded. The recording ended, or went on with another part of the desktop.
- Linux, *Display Capture* on X11: the chosen screen stays the source when another one is connected
  and made the main one. That other one was recorded instead, under the first one's name.
- Linux: the window opens also when the desktop's portal is slow to start or does not answer.
- Linux: with the chosen webcam unplugged, another one is no longer turned on and recorded in its
  place (with WirePlumber 0.5, as on Fedora and Arch).
- Linux, on Wayland: *Show Obs Lite* in the tray menu has the desktop point out the minimized
  window, which only the desktop can bring back. It did nothing.
- Linux: in Japanese or Chinese, Obs Lite closed at every start where the system's font for them is
  a variable one, as on Fedora.
- Linux: the webcam is asked for its best mode up to 1280 pixels wide at 25 fps or more, also as
  JPEG, as on Windows. It took the first one the camera offered, often a small or slow one, and a
  webcam that sends only JPEG did not work.
- Linux: recordings made with NVENC and a GStreamer older than 1.26 showed wrong colours in some
  players. The Flatpak brings a newer one and was not affected.

#### macOS

- On macOS, changing the language no longer makes the next start forget the chosen display and its
  region.
- On macOS, a recording saved to a network share that cannot do a full sync (F_FULLFSYNC) is no
  longer reported as failed and left fragmented: an ordinary sync is used there.
- On macOS, *Mic/Aux* set to the default microphone follows a change of it while Obs Lite runs, and a
  microphone that is unplugged says so instead of recording silence.
- On macOS, the audio of an application is captured too when it has no window on screen, or was
  opened again since the list of applications was made.
- macOS: a window on another Space, as any full-screen one is while Obs Lite is looked at, could
  not be recorded and was dropped as the source.
- macOS: closing the recorded window ends the recording. It could go on with the last picture, as
  macOS does not always say that the window is gone.
- macOS: a display that was disconnected or went to sleep is the source again once it is back, with
  its region, as on Windows. Before, it had to be added again.
- macOS: the display no longer goes to sleep, which ended the recording, while Obs Lite records or
  the replay buffer is on.
- macOS: after the window or the display of the preview changed its size, a region drawn on it
  recorded another part, and screenshots came out at the old size.
- macOS: the preview could stay on an old picture of a window that stopped changing while Obs Lite
  was hidden.
- macOS: the saved source is still selected when the first look at what can be captured fails, and
  Obs Lite no longer stops answering for up to 10 seconds when macOS does not answer.
- macOS: on a keyboard that is not a US one, a hotkey with a letter or a sign was set on the key
  where a US keyboard has it, not on the one pressed in *Settings*.
- macOS: recordings larger than 4096×2304, such as those of a 5K display, no longer stop at their
  first pictures.
- macOS: an unplugged webcam leaves the recording also when macOS does not say that it stopped, the
  free space of disks over 16 TB is right, and settings are saved in a home folder on the network.
- macOS: a recording of a window that is minimized or hidden ends at once and the status bar says
  why.
- macOS: the app has its icon again when it is built with Rust 1.100 or later.

## [0.9.13] - 2026-12-19

### Added

- On Linux X11 desktops, such as Cinnamon, MATE and Xfce on Linux Mint, which have no
  screen-sharing portal, the screen can now be recorded: each monitor is listed in *Sources › + ›
  Display Capture* and read directly, without a dialog, with the pointer. It is the first source
  on a new installation there. Picking *Screen or Window Capture…* on such a desktop says to use
  *Display Capture*. Thanks to @Kura-XXII for asking.
- A *Help* menu next to *File*, with *Check for updates…* (moved there from *File*, on Windows),
  *Report a bug* and the version of Obs Lite.
- With no source yet, the preview shows a *+ Add Source* button that opens the same menu as the
  Sources dock.
- While recording, the window title, and so the taskbar, starts with the recording's length.
- While recording, the status bar shows how big the recording is so far and the space left on its
  disk, such as "1.2 GB · 85 GB free". With less than 5 GB left it turns yellow, as a warning that
  the recording stops if the disk fills up.
- The installer's last page has *Open Obs Lite*, ticked, so Obs Lite starts when you click
  *Finish*. It is not shown after a repair or a removal. *Update now* already opened the new
  version by itself.

### Changed

- The installer's pages show Obs Lite's icon and the app's dark grey instead of WiX's default red
  pictures. The pictures are drawn from the app icon when it is built, and the installer is a
  little smaller.
- On Windows the interface uses the system's own font, Segoe UI, with Segoe UI Semibold for
  titles. It is read from Windows' Fonts folder, so the program does not grow.
- *Start Recording* has a red record dot; while recording, *Stop Recording* is red with a stop
  square, so it is clear at a glance that it records.
- The Sources list shows an icon for each kind of source, in calmer rows that light up under the
  pointer. A click opens a source's options too, as a right-click still does, and the + button
  reads *+ Add Source*.
- A saved recording, replay, screenshot or settings copy shows a green check mark in the status
  bar and a *Show in folder* link, instead of a link that was only found by hovering over the text.
- Secondary text is a grey with the window's blue tint, and the mixer's dB value and the
  recording timer use the interface's font instead of a monospaced one.

### Fixed

- Links, such as *Report a bug*, *Show in folder* and a new version in the status bar, show the
  pointing hand under the pointer, as links do, instead of the text cursor.
- On Windows, recording the screen with a larger mouse pointer, set in *Settings › Accessibility ›
  Mouse pointer and touch*, shows the pointer at that size, as on the screen, instead of the
  standard size. Recording a window already showed it right. Thanks to @xsyanic for reporting it.

## [0.9.12] - 2026-12-19

### Added

- 120 fps can be chosen in Settings › Video › Common FPS Values, next to 30 and 60. It is meant
  for screens of 120 Hz or more. Sizes that H.264 cannot take at 120, such as 4K, are recorded at
  60. Thanks to @n3vzery, and to @OmarIzquierdo727 for the idea.
- The Settings dialog shows the version of Obs Lite in small text at the bottom left.
- *Report a bug*, next to the version in Settings, opens a new bug report on GitHub in the browser
  with the version, how Obs Lite was installed and the system already filled in: the Windows
  version and graphics cards, the Linux distribution, desktop and session, or the macOS version
  and Mac model. Nothing is sent until the report is submitted on GitHub.

### Changed

- Small text is easier to read: the status bar (CPU, messages, errors, a new version), the notes
  in Settings and the version there are drawn at 11 pixels instead of 9.
- On macOS, the webcam uses about 35 MB less memory: a camera that sends pictures wider than 1280
  pixels (such as the MacBook Air's with Background Replacement on) is scaled down by the system,
  and each picture is copied into the memory of the one before. Thanks to @DavidsonRafaelK.
- On Linux desktops that cannot share the screen with apps, such as Cinnamon, MATE and Xfce
  (Linux Mint), the status bar says so in plain words instead of "A portal frontend implementing
  org.freedesktop.portal.ScreenCast was not found". The same for global hotkeys.

### Fixed

- Pause Recording in the tray menu stays disabled until the recording can be paused, as the Pause
  button does. Thanks to @louisdibiasi.
- Clicking × next to a hotkey that is waiting for a key press now stops the wait, so a later key
  press is not taken as the new hotkey. Thanks to @louisdibiasi.
- An audio input that sends an invalid sample (not a number, or infinite) no longer silences the
  mixed sound for a moment: that sample is made silent. Thanks to @louisdibiasi.
- Recordings on Windows say in the H.264 video itself, not only in the MP4 around it, that their
  colours are BT.709. A player that reads only the video had to guess, and one that guessed the
  formula of SD video showed pure red about a tenth darker than on screen.
- On Windows, thin coloured lines keep their colour in recordings: a red line one pixel wide in
  some columns showed grey, and the left edge of a red shape was darker than its right. Each
  2x2 block's colour is now the average of all four pixels, not of the left two.
- The Linux Flatpak reaches the desktop again on systems with an xdg-dbus-proxy older than
  0.1.6, such as Ubuntu 24.04, Debian 12 and Linux Mint 22. Since 0.8.0 the preview stayed black
  with "D-Bus handshake failed": the proxy cut off the connection to the desktop, so no screen,
  camera or shortcut could be asked for.
- On Linux, a quick push-to-talk tap no longer leaves Mic/Aux on when the desktop gives its press
  and its release the same time and the release arrives first. Thanks to @louisdibiasi.
- On Windows, the preview could show stripes of wrong colours while recording, and the recording
  could stutter, on some Intel graphics (seen with an Iris Xe and an older driver, with HDR off)
  (#305). The screen was sometimes handed over in a 16-bit HDR format that Obs Lite read as 8-bit.
  Screen capture now asks Windows for 8-bit pictures, and converts any that still come in 16 bits
  on the graphics card.

## [0.9.11] - 2026-12-14

### Added

- Experimental macOS support, built from source (no signed app): Display and Window Capture and
  desktop audio through ScreenCaptureKit, the microphone and webcams, H.264 with VideoToolbox and
  AAC with AudioToolbox, in the same crash-safe MP4 as on the other systems, with the replay
  buffer, pause, regions and screenshots. Tested only on macOS 27 on a MacBook Air (M4), with its
  built-in microphone and camera; *Application Audio Capture*, global hotkeys and the menu-bar
  icon's menu are there but not tested yet. One Terminal command (`packaging/macos/install.sh`)
  builds and installs it, and updates it when run again. See the README's macOS section.

### Changed

- The preview pictures made on the CPU (on Linux, and on Windows where the graphics card cannot
  make them) are scaled about 25 % faster, with the same pixels.
- On Windows, the preview pictures are made small on the graphics card, and only the small
  picture is read back, instead of reading the whole screen back and averaging it on the CPU. The
  pixels are the same. With the window open and something moving on the screen, Obs Lite used
  about 3.9 % of one core instead of 5.5 % in a test with the preview at 5 fps, and the capture
  thread about a third of its time before; with a microphone on and the screen still, 6.6 %
  instead of 8.2 %. With Display Capture it also uses about 2 MB less memory; with Window Capture
  of a small window, about 5 MB more (the graphics driver's share for the shader).
- The audio meters no longer keep the window drawing when they cannot be seen or show nothing. On
  Windows, while another window covers Obs Lite whole (a game in front, for example), the meters
  rest, as when it is minimized, and start again when it shows. Sound starting on a muted input,
  or on a microphone waiting for its push-to-talk key, no longer wakes the window, and sound
  starting wakes it once instead of twice. In a test with the microphone on and a quiet room, Obs
  Lite used 1.3 % of one core instead of 7.8 % while covered, 2.1 % instead of 8.0 % with
  push-to-talk waiting, and 9.0 % instead of 11.3 % in view. A meter turned up above 100 % now
  also wakes the window for a sound too quiet to show at 100 %.
- On Windows, the frames waiting for the hardware encoder are made as they are needed, instead of
  twelve at the start of every recording: while the encoder keeps up, five are used. Recording
  1080p60 used about 25 MB less memory in a test (236 MB instead of 261 MB); at 4K the seven
  frames no longer made are about 85 MB. The room for the encoder to fall behind is the same.
- On Windows, a screen being captured is no longer copied a second time on the graphics card
  for screenshots: the screenshot reads the captured picture itself. In a test on a 1080p screen
  with an integrated graphics card, Obs Lite used about 8 MB less memory, idle (85 MB instead of
  93 MB) and recording; on a 4K screen the copy was 33 MB.
- The window's font atlas is made at most 4096 pixels wide instead of as wide as the graphics
  card allows (16384 on many), which wasted part of every row it added: about 1.2 MB less memory
  idle in a test.
- On Windows, in Chinese or Japanese, the system font with those characters is mapped into
  memory instead of read into it whole, so only the parts drawn are loaded: Obs Lite used 13 MB
  less memory in Japanese and 19 to 20 MB less in Chinese in a test, the same as in English.
- On Windows, Obs Lite writes the MP4 files itself, as it already did on macOS, instead of
  through Media Foundation's MP4 writer. Each saved replay left Media Foundation holding on to
  memory until the replay buffer was turned off: in a test with a 2-minute replay buffer, Obs
  Lite used 279 MB after four saves instead of 372 MB, and at most 279 MB while saving instead of
  392 MB. Recording uses 2 to 3 MB less memory and the same CPU; the files are the same size.
- On Windows, when a recording is the screen's size, the picture is turned into the encoder's
  format by two small shaders on the graphics card, as OBS Studio does, instead of the graphics
  card's video processor, which took about 35 MB of memory. Recording 1080p60 used 208 to 213 MB
  instead of 242 to 248 MB in a test, and the replay buffer 220 to 223 MB instead of 255 to
  259 MB; the graphics card did less work, and the picture is the same. A recording of another
  size is still scaled by the video processor, as is a card whose shaders draw it wrong.

### Fixed

- The webcam is in a recording from its first frame. It used to come only with the camera's next
  picture after the recording started, so the first frame or two (up to 33 ms with a 30 fps
  webcam) showed the screen alone.
- A screenshot that cannot be written no longer leaves a partial PNG in the recordings folder.
- A recording or replay no longer overwrites a file created after its name was chosen; the save
  reports an error instead.
- On Linux, a connection from the camera portal that has already closed is no longer handed to
  GStreamer's PipeWire device provider, which sometimes waited forever on one (it hung the tests
  now and then); the camera list is empty that time instead.

## [0.9.10] - 2026-12-12

### Added

- Each release also has its build provenance attestation as a file
  (`obs-lite-<version>.sigstore.json`), to verify the files without asking GitHub for it, and an
  SBOM in CycloneDX format for Windows and for Linux (`*.cdx.json`) listing the crates compiled
  in, with their versions, licenses and hashes.
- A Stretch to 16:9 checkbox (right-click the source, next to Capture Cursor). It widens a
  source narrower than 16:9 to fill the 16:9 frame at its height, so a narrower display records
  with no black bars at its sides. It is one setting for all sources. A window resized during
  the recording is shown as without Stretch, except on Linux with a GPU, where it stays
  stretched. The widened frame is at most 3840x2160, which hardware encoders take at 60 fps.
- Two more recording quality presets in Settings › Output, between the three there were: Good
  Quality (9 Mbit/s at 1080p60, between 6 and 12) and Very High Quality (18 Mbit/s, between 12
  and 24). Like the others, they scale with the resolution and frame rate.

### Changed

- The webcam's picture in the preview is updated at the preview's rate (5 a second by default,
  Settings › Video), like the screen's, instead of with every picture the camera sends (up to 30
  a second), and is made with one copy fewer. With the webcam on and the window open, Obs Lite
  used 10.5 % instead of 13.7 % of one core in a test with no sound playing, and 14.2 % instead of
  16.2 % with music, with a camera sending 10 pictures a second. Recordings still get every camera
  picture.
- A preview picture that is the same as the one shown no longer draws the window again. Drawing
  the window made Windows report a changed screen, even with Obs Lite hidden from capture, so on
  a still screen the window kept drawing itself at the preview's rate. With the window in view and
  nothing else moving, Obs Lite now uses about 0.5 % of one core instead of 3.6 % with the
  preview at 5 fps, and about 2.6 % instead of 23 % at 30 fps.
- The webcam's picture is scaled to its place in the recording about three times faster, with the
  same result: at 1080p with the webcam at its default size, 1.05 ms a picture instead of 3.4,
  about 6 % of one core less while recording with a webcam sending 30 pictures a second.
- On Linux, each webcam picture is copied row by row into a buffer of its size instead of byte by
  byte: about four times faster (0.7 ms instead of 3.1 for a 1280x720 picture, timed on Windows
  with the same code), for every picture the camera sends.
- While recording, the window wakes just after the timer's next second instead of every quarter
  of a second, so it draws about once a second instead of four times when nothing else changes.
  The timer also shows each new second sooner (within about 30 ms instead of up to 250 ms).
- On Windows, while recording, a frame due when nothing on the screen or the webcam changed since
  the last one reuses that frame's conversion for the encoder instead of converting the same
  picture again, and the thread that makes frames sleeps until the next one is due instead of
  waking every few milliseconds. On a still screen at 1080p60, Obs Lite used about 15 % fewer CPU
  cycles (about 2.5 % of one core less); the recording is the same.
- On Windows, the microphone is read when Windows says a packet is ready, instead of being looked
  at every 5 ms: its thread uses half the CPU, and its packets reach the mixer more evenly (at
  most about 11 ms apart instead of 15).
- On Windows, the webcam's pictures are turned into RGB by Media Foundation's advanced converter
  instead of the simple one, with the colours they had. With a 720p webcam at 30 fps and the
  window open, Obs Lite used 11 % of one core instead of 19 %, and about 10 MB more memory.
- On Windows, each webcam picture is copied into the memory of the one before once nothing shows
  it any more, instead of a new buffer for each. The camera's thread uses less than half the CPU
  (40 million cycles a second instead of 94 with a 720p webcam), and Obs Lite as a whole 18 % less.
- The webcam's picture in the preview goes on screen with the screen's picture, in one redraw of
  the window instead of one each. On a moving screen with the webcam on, the window is redrawn 5
  times a second instead of 10 (preview at 5 fps), and Obs Lite used 10.0 % of one core instead
  of 12.2 %. On a still screen the webcam's picture keeps its own clock, as before.
- On Windows, no preview pictures are made while another program's window hides the whole Obs
  Lite window, as a game or a maximized browser over it: as when it is minimized. On a moving
  screen with the window covered, Obs Lite used 37 million CPU cycles a second instead of 128
  (about 1.2 % of one core instead of 4.2 %). Only one window over all of it counts, and never
  one that can be seen through, so the preview never stops while any of it is in sight; it goes
  on with the next picture once the window shows.
- On Linux, recording with the webcam when frames are drawn on the CPU (no VA-API), the frame
  with the webcam on top is made again only when the screen or the webcam changed, in the memory
  of the last one, instead of a new 8 MB copy for every frame (60 a second at 1080p60).
- On Linux, when not recording, the webcam's pictures are converted only as often as the preview
  can use them (two for each preview picture: 10 a second at the default 5 fps) instead of all
  the camera sends (up to 30); the others are dropped before they are converted. While recording,
  all of them still are.

### Fixed

- A screenshot refuses a file name taken by another save after it was chosen, reporting an
  error instead of overwriting that file. Saves in the same app still get different names.
- The General and Audio pages in Settings, and the General heading, now use the chosen language
  instead of keeping their English/Spanish names.
- On Linux, rebinding global hotkeys discards errors from the previous portal request. An old
  failure no longer disables push-to-talk after the replacement binding succeeds.
- Settings no longer saves a hotkey containing the Windows/Super key as a different hotkey
  without that modifier. It keeps waiting for a supported combination instead.
- A long status message or saved-file path no longer pushes the timer and CPU reading beyond
  the window's edge. The message uses the space left after the indicators and update link.
- Closing Obs Lite while a recording is being saved waits for the save to finish, even if it
  takes more than ten seconds, instead of exiting while the MP4 is still being written.
- If damaged settings cannot be moved to `settings.json.bad`, Obs Lite reports the failure and
  leaves the original file alone instead of saving over its only copy.
- On Windows, starting Obs Lite again while it runs (for example minimized to the tray, with no
  taskbar button) brings back the open window instead of starting a second Obs Lite, which used
  twice the resources, could not use the hotkeys and saved its settings over the first one's. A
  portable copy with its own settings still runs beside it.
- On Windows, Window Capture finds the saved window again at start-up when its title changed in the
  meantime (Discord shows the channel in it), instead of capturing the main display. If the exact
  title is not there and the application has only one window open, that one is used.
- At start-up, Obs Lite forgets the recording it repairs before repairing it, not when it closes.
  If a damaged file ever made the repair crash, only that start would end; the next ones would not
  try it again.
- If the settings file cannot be read at start-up (another program holds it, such as a sync tool
  or an antivirus, or access is denied), Obs Lite says so and starts with the defaults, but no
  longer saves them over the file when it closes, which lost the user's settings. It tries again
  for a moment first, and the next start reads the file as usual. While the file cannot be read,
  a save also leaves it alone instead of losing the recording to repair saved in it.

## [0.9.9] - 2026-12-07

### Added

- Every hotkey can have a second combination: + beside it in Settings › Hotkeys asks for one, and
  × takes it away again (on Windows, clearing the first moves the second up). Both work the
  same; with two for push-to-talk, Mic/Aux is heard while either is held. Settings saved with a
  second combination still open in older versions, which keep only the first. The French name of
  Pause / Resume Recording is shorter, to fit beside the new button.
- On Windows, with *Show notifications* on, a hotkey that starts or stops the recording or the
  replay buffer shows a small notice for two seconds at the top of the screen with the mouse
  ("Recording started", "Replay buffer stopped"…), so it can be seen that the hotkey worked from a
  game or another program. Like the Obs Lite window, it is kept out of every capture, so it never
  ends up in the recording; a Windows notification would. It takes no clicks and no focus. On
  Linux there is none, as the desktop would record it.
- The window opens where it was and as big as when Obs Lite last closed, maximized if it was. On
  Windows, if that place is on a screen no longer connected, it opens where Windows puts it. On
  Linux only its size and whether it was maximized are kept: the desktop decides where it goes.
- On Windows, push-to-talk can now also be Left Ctrl, Left Alt, either Shift or Caps Lock alone,
  besides Right Alt and Right Ctrl: press and let go of the key in its field, with no other key
  pressed meanwhile (letting go of Shift after a refused Shift+T sets nothing). The left and right
  keys are told apart, and the Left Ctrl that comes with AltGr does not count as Left Ctrl: when
  Left Ctrl is pressed, Obs Lite waits to see whether a Right Alt follows, so the microphone turns
  on about 40 ms later. The keys still do what they do in Windows, as only a keyboard hook could
  stop that: Caps Lock turns capitals on and off, letting go of Alt by itself (Left Alt, or Right
  Alt on layouts without AltGr) selects the menu of the program in front, and Windows offers
  Sticky Keys after five Shift presses in a row and
  Filter Keys after Right Shift is held for eight seconds (both can be turned off in Windows'
  accessibility settings).

### Changed

- The icon is on the app's blue instead of dark grey, so it is no longer mistaken for another
  recorder's icon with a red dot in a white ring (#217). The website's icons match.
- The Sources, Audio Mixer and Controls docks lose their outlines, and the lines between the menu,
  the preview, the docks and the status bar are gone: the docks are a little lighter than the
  window around them instead, which is a little darker.

### Fixed

- At some window sizes the preview went back and forth between two sizes a pixel apart with every
  picture, so it seemed to pulse and looked blurrier than it is. Its shape now comes from the
  source, and a picture as wide as the preview is drawn pixel for pixel.
- On Windows, the folder picker of Settings › Output and the *File › Export Settings* dialog now
  belong to the Obs Lite window: they stay in front of it, and Obs Lite no longer looks frozen
  behind them. Thanks to @louisdibiasi.
- On Windows, the preview keeps the rate set in Preview FPS when frames come a little late: at 30
  it showed about 24 pictures a second, now 29. Thanks to @louisdibiasi.
- On Linux too, the preview keeps the rate set in Preview FPS when frames come a little late, with
  the same rule as on Windows.
- On Windows, a preview turned on again shows the source as it is now, even when the source
  changed while the preview was off and has stayed still since; before, it could keep showing the
  old picture. Thanks to @louisdibiasi.
- When the settings file cannot be written, OK in Settings now says so in the status bar instead
  of closing as if it worked. The choices still apply, are saved as soon as the file can be
  written, and the message then goes away. Thanks to @louisdibiasi.
- The Settings dialog keeps its width on every page: in some languages a page with long labels
  (Audio in Russian or Spanish, Output and Hotkeys in French) made it wider than the others. The
  German and French text shown while a hotkey waits for its keys is shorter, to fit.
- On Windows, a game started behind an anti-cheat (some Steam games) is now in the list of
  applications whose sound can be recorded. Before, only Steam itself was there, and recording it
  gave no sound. Its window in Window Capture now also shows its program name.

### Security

- serde_json is updated to 1.0.157, which fixes two problems published on 2026-12-06
  (RUSTSEC-2026-0649 and RUSTSEC-2026-0650). The one that could matter here: a very deeply nested
  JSON text could overflow the stack while being read. Obs Lite reads JSON from its settings file
  and from GitHub's answer to the update check.

## [0.9.8] - 2026-12-06

### Added

- Push-to-talk for Mic/Aux: a new hotkey in Settings › Hotkeys. With one set, Mic/Aux is heard
  only while its key is held, and its meter is grey otherwise; a muted Mic/Aux stays muted while
  it is held. With a usual key combination it costs nothing while the key is up: on Windows the
  key is checked every 50 ms only while it is held, so the microphone goes silent at most 50 ms
  after it is let go. If the hotkey
  cannot be registered, or the desktop gives it no key, Mic/Aux is heard as before and the status
  line says so. On Linux it needs a desktop that tells when a shortcut is let go; otherwise
  Mic/Aux stays on after the first press.
- On Windows, push-to-talk can be Right Alt or Right Ctrl alone: press and let go of the key in
  its field. Windows cannot register a modifier key alone as a hotkey, so while one is set Obs
  Lite is told of every key going down or up and looks only at that key (through Windows' raw
  input, not a keyboard hook). While the key is held it is also checked every 50 ms, so the
  microphone still turns off when Windows does not send the release, as on a UAC prompt or
  Ctrl+Alt+Del. On Korean layouts, which give the key another code, that check does not work;
  there the next press and release turns the microphone off. With AltGr on Right Alt, typing an
  AltGr character turns the microphone on for as long as AltGr is held.
- Preview FPS in Settings › Video: 5 (the default), 10, 15 or 30 preview pictures a second;
  recordings are not affected. The preview now keeps the rate it is set to (before, it skipped
  some pictures, so the default 5 made fewer). With the screen in motion and the window open, the
  test PC used 7.0 % of a CPU core before, and now 8.8 % at 5 and 22.6 % at 30.
- On Windows, *File › Check for updates…* looks for a new release when asked, also with the
  start-up check turned off, and says whether Obs Lite is up to date or the check failed. Thanks
  to @louisdibiasi.

### Fixed

- When saving the settings fails just as a recording starts (a full disk, or another program
  holding the settings file for a moment), Obs Lite no longer forgets that recording once a later
  save works: if Obs Lite then closes without finishing it, it is still repaired at the next
  start. In the same way, a recording already repaired is no longer looked at again. Thanks to
  @louisdibiasi.
- An error writing the sound of the first moments of a recording now stops the recording and is
  reported, like any other write error, and what was recorded until then is kept; before, it was
  ignored and the recording was reported as saved without that sound. Thanks to @louisdibiasi.
- When a sound device stops (unplugged, say), its meter drops to silence instead of staying lit
  at its last level, and the window no longer keeps redrawing for it. Thanks to @louisdibiasi.
- On Linux, with the language left to the system, Obs Lite uses the first language of the
  desktop's list that it has: with Swedish and then German, it shows German instead of English.
  English listed before German still gets English. Thanks to @louisdibiasi.
- Exporting the settings over the settings file in use (a portable copy) now says when it fails,
  instead of "Settings exported" while the old file stays. Thanks to @louisdibiasi.
- OK in Settings no longer undoes what changed while it was open: during a recording, a Mic/Aux
  muted with its hotkey went back to unmuted on screen while it stayed muted in the recording.
  Thanks to @louisdibiasi.
- On Linux, a sound input that ends by itself shows Error, and is started again by OK in
  Settings or the next recording; before, it looked fine and recorded silence. Thanks to
  @louisdibiasi.
- On Linux, closing Settings twice quickly no longer leaves the global hotkeys not working.
  Thanks to @louisdibiasi.
- When saving the settings in the background fails (a full disk, say), it is tried again every
  second until it works; before, the change was only saved when Obs Lite closed normally or
  another setting changed. Thanks to @louisdibiasi.
- On Linux, changing the hotkeys twice in a row could, rarely, leave the previous hotkey listener
  running, so that a hotkey press could act twice. Thanks to @louisdibiasi.
- On Windows, with *Minimize to the system tray* on but no tray icon (it could not be created),
  minimizing keeps the taskbar button; before, the window could only be brought back with
  Alt+Tab. Thanks to @louisdibiasi.
- Exporting the settings over the settings file in use through another spelling of its path (a
  different letter case, say) no longer forgets the recording to repair after a crash. Thanks to
  @louisdibiasi.

## [0.9.7] - 2026-12-05

### Changed

- Obs Lite wakes up less often, so it uses less CPU: while recording with silent meters the
  window is drawn 4 times a second instead of 15 (the timer counts whole seconds), and on Windows
  the desktop sound is checked every 10 ms instead of every 5 ms once nothing has played for
  50 ms. On the Windows test PC the desktop sound's thread went from 1.1 % to 0.6 % of one core,
  and while recording 1080p60 from the window the window's thread went from 2.5 % to 0.7 %.
  Thanks to @luvmad.
- On Windows, the main screen comes first among the screens, so it is the one Obs Lite starts
  with when no source was chosen yet; on a PC whose screens Windows lists in another order, it
  started with another screen. The screens keep their numbers, so a saved choice still finds its
  screen. Thanks to @luvmad.
- The interface library, egui, is updated to 0.38: Japanese and Chinese text now sits on the
  same line as the Latin text next to it, instead of a few pixels higher. The Windows executable
  grows by 367 KB, to about 8 MB.

### Fixed

- On Windows, recording a screen that keeps changing no longer loses frames. On the test laptop
  (Intel graphics, 144 Hz screen), recording 1080p60 while typing and scrolling in an editor lost
  about a quarter of the frames: Obs Lite waited for each new desktop picture holding the
  graphics device, and making and encoding the frames had to wait for it, at times for hundreds
  of milliseconds. It now looks for the new picture without waiting, as OBS Studio does; the same
  test records every frame (1854 of 1854 in 31 s), and a screen changing every frame, where 28 %
  of the frames were lost, now loses none. Recording uses about 5-15 % more CPU, mostly to encode
  the frames that were lost before (per frame, a fifth to a quarter less); with the window open
  and not recording it uses less. Thanks to @luvmad, who suggested it.
- On Windows a recording starts when it is started: before, it began late (1.5 s on the test PC
  for the first recording since Obs Lite opened, 0.4 s for later ones), and what the screen
  showed meanwhile was not in the file. The graphics card's encoders are now
  looked up once, in the background when Obs Lite opens, instead of at the start of every
  recording. The CPU and memory use stay the same.
- A folder path copied in another app can be pasted into *Settings › Output › Recording Path*
  with Ctrl+V, and the path there can be copied out with Ctrl+C; before, both only worked inside
  Obs Lite. The Windows executable grows by 64 KB. Thanks to @luvmad.

## [0.9.6] - 2026-12-05

### Fixed

- Window Capture records games in exclusive full screen, such as Minecraft Java, which it showed
  as one frozen picture. While the window fills its screen exactly and no other window shows on
  that screen, Obs Lite records the screen instead, as Display Capture does, and goes back to the
  window as soon as that changes (Alt+Tab, windowed mode, another window on top), so the rest of
  the desktop is not recorded. Click-through overlays drawn over games (Steam's, Discord's) are
  recorded with it. A recording goes on without a cut, and the CPU use stays the same (#146).

## [0.9.5] - 2026-12-04

### Added

- *Enable Preview* in the preview's right-click menu: unticked, the preview is not drawn and
  Obs Lite uses about half the CPU while its window is open (0.2–0.3 % instead of 0.5 % on the
  test PC, with a video playing on screen). Recording is not affected.
- The Audio Mixer's volume can go above 100 %, up to +12 dB, for a quiet microphone or source.
  100 % is now in the middle of the slider, marked, and a double click goes back to it. The
  sliders move only when dragged by their handle, so a stray click on one changes nothing. If
  the channels together go over the maximum, the limiter keeps the recording from distorting, as
  before.

### Changed

- The webcam can be moved and resized on the preview also while recording or while the replay
  buffer runs; the recording follows at once.
- The Audio Mixer looks more like OBS Studio's: each channel has a stereo meter (left and right)
  that moves smoothly and holds its peaks for a moment, and the level next to it shows the volume
  set with the slider instead of the sound's level. Thanks to @moongetsu.

### Fixed

- Display Capture records games in exclusive full screen, such as Minecraft Java, which were
  recorded as one frozen picture on Windows 10. Like OBS Studio's, it now duplicates the screen
  (DXGI Desktop Duplication); it uses the previous way only where that cannot start, and the CPU
  use stays the same or lower (#146).
- Window Capture follows a game that closes its window and opens a new one with the same name
  (when switching between full screen and a window) instead of losing the source; a recording
  of it still stops and is saved. A window that Windows stops capturing while it is still open
  now says so, and suggests Display Capture.
- Long window titles in the *+* menu no longer take two or three lines (the full title shows on
  hover), and a long source name in the Sources list ends in "…" instead of being cut off.

## [0.9.4] - 2026-12-04

### Added

- Notifications, off by default: with *Settings › General › Show notifications* on, a desktop
  notification says when a recording, a replay or a screenshot has been saved, also while a game
  or another window covers Obs Lite. Thanks to @moongetsu.

### Changed

- The tray icon is half transparent while only the replay buffer runs, so it no longer looks the
  same as while recording. Thanks to @moongetsu.

## [0.9.3] - 2026-11-28

### Fixed

- On Windows, *Web* and *Download* in the new-version notice opened the Documents folder
  instead of the website.

## [0.9.2] - 2026-11-28

### Added

- *File › Export Settings*: saves a copy of the settings in use wherever you choose.
- Portable settings: with a `settings.json` next to `obs-lite.exe`, Obs Lite keeps its settings
  there instead of in `%APPDATA%`. Export them there to make the portable version fully portable.
  Without that file nothing changes.
- The interface is also in Brazilian Portuguese (*Português (Brasil)*), translated by a user. It
  is also used when the system is in Portuguese from Portugal.

## [0.9.1] - 2026-11-23

### Added

- *Update now* in the new-version notice, for a copy installed with the installer: Obs Lite
  downloads the new installer, checks it against its SHA-256 published by GitHub, closes,
  installs it with only a progress bar and opens again. Not offered while recording or while the
  replay buffer runs, nor to the portable version, which gets the link to the website; *Web*
  next to it opens the website too. The status-bar link now opens the notice again instead of
  the website.

### Changed

- The new-version notice links to the [website](https://25dark25.github.io/ObsLite/) instead of
  the release page on GitHub. The website offers the same kind of file as the copy that opened
  it, the installer or the portable zip, and says what to do once it is downloaded.
- The new-version notice's "Don't remind me of this version" is now "Don't remind me", so the
  buttons take less room.

## [0.9.0] - 2026-11-23

### Added

- The webcam can go anywhere on the recording, at any size: drag it on the preview to move it, or
  its corner to resize it. Where it is and its size are kept for the next start. This replaces
  the four corners and three sizes; a webcam already in a corner stays where it was.
- Each release file has a build provenance attestation from GitHub, which shows that it was built
  by this repository's *Release build* workflow and from which commit
  (`gh attestation verify <file> -R 25Dark25/ObsLite`).

### Changed

- A source's options are on a right click on it in *Sources*, instead of the *Properties* button:
  the cursor and the region for a display or window, *Remove* for the application audio and the
  webcam.

### Fixed

- Repairing a recording after a crash or a power cut is safer. Zeros left at the end of the file
  no longer make the repaired recording unplayable; a recording damaged before its end is left as
  it was instead of being cut at the damage; a damaged file no longer crashes Obs Lite at every
  start; and on Windows a recording that another Obs Lite is still writing is left alone.
- The replay buffer no longer grows without end with an encoder that makes keyframes further
  apart than asked: once it holds twice its length, it asks for one.
- Opening Settings during a recording no longer turns off the global hotkeys: Stop and Pause
  still work from another application.
- A region that no longer fits its source (a window made smaller) now stops the recording or the
  screenshot with a message, instead of the whole source being recorded, including what the
  region was drawn to leave out.
- Linux: opening the source menu, or showing a folder chosen through the portal, no longer
  freezes the window while the portal does not answer: it is waited for 2 seconds at most.
- Linux: a recording whose encoder does not finish in time now says that its end may be missing,
  instead of being reported as saved.
- Linux: frames handed over in memory are read with the row layout the desktop gives, so a
  desktop that pads or offsets them no longer gives a sheared picture.
- Linux: changing the hotkeys twice in quick succession no longer leaves the old combinations
  taken until Obs Lite exits.
- A screenshot with the webcam overlay of a source 1 pixel wide or high no longer crashes
  Obs Lite.
- Windows: a webcam picture is read only if all of it lies in the memory the camera handed over,
  even when the camera reports a size its picture does not have.
- Windows: stopping a recording, or quitting, no longer waits for good on a hardware encoder
  that stops answering: after 10 seconds the file is finished with what was written.
- Windows: recording no longer depends on the screenshot copy to make the capture device safe to
  use from several threads. If that copy failed (for example with the GPU's memory full), the
  recording could get corrupted pictures or stop.
- Removing or switching the webcam, or quitting, no longer freezes the window for good when the
  camera stops sending pictures without an error: it is waited for 2 seconds at most.
- Linux: recording, or quitting, while the screen-sharing dialog is open no longer freezes the
  window until the dialog is answered.
- A settings file that can no longer be read (for example after a hand edit) is kept as
  `settings.json.bad` instead of being overwritten with the defaults. Values edited by hand are
  kept within limits (a replay buffer of hours filled the memory; a relative folder
  put recordings wherever Obs Lite was started from).
- A chosen audio device that is unplugged when Obs Lite starts stays chosen: the default device
  is used until it is back, instead of the choice being forgotten.
- Two Obs Lite windows saving their settings at the same moment can no longer leave an unreadable
  settings file.
- Windows: *File › Show Recordings* and *Show in folder* open the right place when a folder name
  has a comma.

### Security

- Windows: the link to a new version is opened only if it is a release page of this project, and
  Explorer is always started from the Windows folder, never from the folder Obs Lite is in (which
  for the portable build may be a downloads folder).

## [0.8.0] - 2026-11-22

### Changed

- The window, the tray and the messages call the app Obs Lite, as the Start menu and the
  applications menu already did. File names and the settings folder stay `obs-lite`.
- Linux: the applications menu shows the description in the new languages too.

### Fixed

- Starting a recording no longer holds up the window, the audio and the webcam while the encoder
  is made: on Linux, trying the installed H.264 encoders out can take seconds, during which the
  window stopped drawing.
- Linux: the webcam works with PipeWire before 1.2 (Ubuntu 24.04, Debian 12). Asking its
  GStreamer source for a setting it did not have yet kept the camera from starting.
- Linux: closing Settings left a thread of the global shortcuts waiting until the next shortcut
  press, one more each time; the replaced listener now ends at once.
- Linux: stopping after the encoder failed during the recording no longer waits 10 s (and 10 s
  more if the audio encoder failed too) for an end of stream that cannot come.
- Linux: a recording whose file writer cannot start leaves no empty `.mp4` behind.
- A recording whose final index was cut short (Obs Lite stopped, or the disk filled, while the
  file was being finished) is repaired at the next start; it stayed unrepaired for good.
- A setting that cannot be read (a value from a newer version after going back, a hand edit of
  the wrong type) only loses itself. Every setting was reset, and the file overwritten on exit,
  the recording to repair included.
- A mis-click while choosing a region to record keeps the region there was; it was silently
  dropped, and the next recording took the whole source.
- Exit waits for a screenshot still being written; closing right after taking one could leave
  a PNG cut short.

## [0.7.0] - 2026-11-08

### Added

- The interface is also in German, French, Italian, Polish, Russian, Japanese and Chinese
  (Simplified and Traditional), following the system language or chosen in Settings › General.
  These are machine translations; corrections are welcome. Japanese and Chinese use the system's
  font for those characters; without one, obs-lite shows in English and says why.

## [0.6.0] - 2026-11-07

### Changed

- Windows: a GPU that cannot convert the picture for the encoder now stops the recording with
  that error; the recording was green, with nothing in it.
- Windows: the C runtime is inside obs-lite.exe. The build needed VCRUNTIME140.dll, which a fresh
  Windows does not have (other programs bring it), and did not start there.

- The project moved to https://github.com/25Dark25/ObsLite (the old address redirects there), so
  that the Flatpak's id matches it, as Flathub requires. The Linux metainfo has a screenshot,
  brand colours, the smallest screen it fits and notes for the last release.

### Fixed

- Pausing a recording no longer pauses the replay buffer: the encoder goes on, and only the file
  leaves the pause out, going on at a keyframe asked for on resuming. The timer shows the file's
  length.
- Linux: recording with VA-API (Intel, AMD) keeps the desktop's frames on the GPU, as on Windows:
  they are cropped to the region, converted, given the webcam on top and encoded there, and only
  the preview (small) and screenshots are brought into memory. Recording 1080p60 on Intel went
  from about 40 % to 11 % of a CPU core, and from 165 to 140 MB of memory; with a region, the
  webcam and the preview, from about 42 % to 22 % (measured in the same session). Where the
  desktop cannot send its frames so, or the GPU cannot encode them, they are taken in memory as
  before.
- Linux: recording takes less CPU again: the desktop's picture is no longer converted twice (it
  is taken in the format the desktop sends when obs-lite can use it), and the whole picture is no
  longer copied for every frame. Recording 1080p60 with VA-API on Intel went from about 50 % to
  39 % of a CPU core.
- Linux: recording takes less CPU: the conversion for the encoder no longer runs on every thread
  (which cost more than it saved), and NVENC converts the picture on the GPU itself. Recording
  1080p60 with VA-API on Intel went from about 61 % to 49 % of a CPU core.
- Linux: obs-lite no longer processes every frame a desktop sends when it sends more than needed;
  on COSMIC, which sent about 80 a second for a still screen, the idle preview went from about
  20 % to 4 % of a CPU core.
- Recordings, replays and screenshots made in the same second no longer write over each other: a
  name already in use gets " (2)", " (3)" and so on.
- A second obs-lite started while the first is recording no longer "repairs" the recording the
  first is still writing, which corrupted it.
- A recording path typed empty or relative in Settings is not taken; recordings went to whatever
  folder obs-lite was started from.
- The settings file is replaced whole, so a crash or a full disk while saving no longer resets
  every setting.
- Windows: when the hardware encoder fails mid-recording (a GPU reset, a driver error), the
  recording stops with the error instead of hanging on "Saving…", or hanging obs-lite on exit.
- Windows: desktop audio and the microphone follow the default device: switching to headphones
  after obs-lite started left them on the old device, and desktop audio was silent in every
  recording until a restart. An unplugged default device is opened again once there is one.
- Windows: application audio no longer builds up delay after the system is briefly busy, and
  packets Windows marks as silence are silent.
- Windows: the window no longer redraws about 100 times a second while there is sound.
- Windows: while the encoder was falling behind, a frame could be drawn over before the encoder
  had read it, showing frames out of order or half drawn.
- A recording that cannot be written (a folder that cannot be written to, a full disk, an encoder
  that fails) now stops at once and says why. Before, the timer kept running and the problem only
  showed at Stop, audio for the file piled up in memory, and the file was left unfinished even
  when most of it had been written. Now it is finished, keeping what was recorded until then, and
  the message says where. A replay that fails to save is finished too.
- Turning a recording into a regular MP4 now puts its new index on the disk before the old ones
  become padding: a power cut right after stopping could leave a file with no index at all.
- A recording whose conversion was interrupted is finished at the next start with one index, not
  two (the second one missing samples).
- Linux: a failing encoder or a full disk is noticed while recording; before, every later packet
  queued in memory and the recording was reported as saved, cut short. If the encoder cannot be
  started, the error is shown instead of sharing the screen again and again.
- Windows: capture works again on Windows 10 and on Windows 11 before 24H2. obs-lite asked
  Windows for a minimum time between frames, which only 24H2 and later support, so elsewhere no
  source could be previewed, recorded or captured.
- Windows: the arrow keys and `=` `[` `]` `` ` `` can be global hotkeys.
- Windows: the webcam overlay picks a mode of at least 25 fps when the camera has one; many
  webcams offer 720p uncompressed at only 10 fps before 720p compressed at 30.
- Windows: a camera that changes its picture size mid-stream no longer makes obs-lite read past
  the end of a picture, and having no camera at all is handled cleanly.
- Windows: installing a rebuilt package of the version already installed replaces it instead of
  adding a second Obs Lite to the list of apps.
- Windows: a window with an odd width or height is recorded sharp, losing its last column or row,
  instead of being scaled down on every frame with a black line at the edge.
- Flatpak: a recording folder typed by hand that is not shared with obs-lite is refused, with a
  message to choose it with Browse; recordings, replays and screenshots saved there were in the
  sandbox's memory and lost when obs-lite closed.
- Linux: obs-lite's language follows LANGUAGE, as other applications do.
- Linux: clearing every hotkey releases its combinations; the desktop kept taking them from other
  applications until obs-lite closed.
- Linux: an unplugged camera ends with a message instead of leaving its last picture frozen.
- Linux: a recording path that is not valid UTF-8 is refused instead of the file going elsewhere.
- Windows: a failed preview picture, or a failed copy kept for screenshots, no longer stops a
  recording.
- An audio input that stalled for a moment (a busy system) no longer stays late against the video
  for the rest of the recording; a device a little faster than the clock no longer drifts up to
  100 ms late either.
- Windows: windows the desktop hides (suspended Store apps, windows on other virtual desktops) are
  no longer offered as sources or for application audio; capturing them gave no picture.
- Linux: an H.264 encoder that is installed but fails at its first picture no longer makes the
  recording fail: each one is tried on one picture of the recording's size, and the next is used
  if it fails. For example, Ubuntu 24.04's NVENC encoder (GStreamer 1.24) fails with NVIDIA's
  595 driver; obs-lite then uses the next encoder (software if no other works).
- `--selftest` with a negative or endless length no longer aborts mid-recording.
- Linux: when the desktop's screen-sharing portal crashes, the capture now carries on: obs-lite
  starts sharing again from the remembered choice, without the dialog, and a recording keeps going
  with the picture frozen for under a second. Before, the preview was lost and a recording
  stopped. COSMIC's portal (Pop!_OS 24.04) crashes every few seconds to minutes. Stopping sharing
  from the desktop, or closing a shared window, still ends the capture.
- Linux: recording failed at once wherever a hardware H.264 encoder was found: the hardware H.264
  encoders (VA-API and NVENC) only take NV12 pictures, and obs-lite gave them I420. Software
  encoding (x264), used where there is no GPU, was not affected.
- Escape while setting a hotkey cancels only that, not the whole Settings dialog with its changes.
- Setting a hotkey that another action has takes it from that action; before, the second one
  failed and the message blamed another application.
- While Settings is open, the tray does not start a recording or the replay buffer (it says to
  close Settings first): OK there then undid part of the new recording's state.
- An audio device that failed (unplugged, then plugged back in) is tried again when a session
  starts, or on OK in Settings.
- A screenshot asked for while a recording is being saved says to wait, instead of asking for a
  source.
- The Hotkeys page now says why it is greyed out during a session, as the other pages do.
- Menus close when a session starts, so an open one can no longer remove the camera or the
  application audio from a running recording.
- A minimized window no longer wakes 15 times a second after loud audio.
- Windows: the update check and starting a capture no longer lean on COM started by other
  threads. Once those threads had ended, Windows unloaded code that was still in use, and the
  next call crashed the process. The tests crashed so about once in 20 runs; it was not seen in
  the app, whose window keeps COM running.
- Pausing a recording, resuming and pausing again before the file went on took the first pause
  out twice: the rest of the recording got times from before what was already in it, or was
  dropped, and the timer went back.
- Saving a replay no longer copies the whole replay buffer while the encoder waits for it: with a
  long buffer (minutes, high quality) the copy took up to about half a second and took memory
  again, the window stopped for that time and a recording running at the same time lost frames.
- An encoder that fails while only the replay buffer runs (a GPU reset, a driver error) now
  stops it and says why. Before, the replay buffer went on saying it was on but kept nothing new,
  and a recording started afterwards got no frame and said only "no frame was encoded".
- A capture that ends with an error (the encoder could not be started, the screen-sharing
  dialog was cancelled, a missing plugin on Linux) shows that error, instead of "The source is
  no longer available".
- A power cut (or a crash of the system) while a recording was being made regular could leave a
  file that the repair at the next start made unplayable, taking its only full index for padding,
  or that players read as empty. The initial index is now made padding first and put on the
  disk before the fragments' indexes, and the repair takes only an index before the fragments
  for the initial one.
- Starting obs-lite after a recording no longer reads the whole box list of that recording
  again, looking for something to repair, before the window shows; on a hard disk or a network
  folder after a restart this could take seconds or more. Only a recording that was not finished
  whole is checked.
- Linux: an obs-lite started while another one was recording (after the first one was closed)
  could take that recording for one cut short and "repair" it while it was still being written,
  ruining it. A recording is now locked while it is written, and the repair leaves a locked file
  alone (and checks it again at the next start).
- Windows: a computer that slept while recording no longer fills the recording with the time
  asleep. obs-lite made up for it at once on waking: all that silence was allocated (gigabytes
  after a night, enough to crash it), encoded and written. The time asleep is now left out of
  the recording, as on Linux.
- When the computer fell behind and frames were skipped, the video lost that time and ran ahead
  of the audio, more with every skip (on Windows about half the skipped time was lost). Each
  frame now lasts until the next one, in recordings and saved replays.
- Opening the + menu after the recorded window was closed no longer selects the first display by
  itself: it went on to record that display (with the region drawn on the window) while the
  preview stayed black. The source changes only when one is chosen; a saved region is dropped at
  start-up too when the saved source is not there.
- Windows: Application Audio Capture follows an application that was closed and opened again
  while obs-lite stayed open. It stayed bound to the old process: the application's channel
  recorded nothing, and desktop audio no longer left the application out.
- Windows: a webcam whose picture rows are padded (picture widths such as 424 or 1366) no
  longer stays blank: every such picture was skipped.
- Windows: Application Audio Capture lists Store apps (Calculator, Media Player…) by their own
  names and records them. They were all one entry, "ApplicationFrameHost.exe", which recorded
  silence.
- A webcam that stops (unplugged, access taken away, its stream ended) no longer leaves its last
  picture frozen in the preview, screenshots and recordings. The status bar says so, a recording
  going on stops showing it, and the camera is tried again when the next recording or replay
  buffer starts.
- A webcam no longer wakes obs-lite for every picture (about 30 times a second) while the window
  is minimized or in the tray, as the screen preview already did not.
- Linux: removing or changing the webcam, or closing obs-lite, while the desktop is still asking
  whether obs-lite may use the cameras no longer freezes the window until that is answered.
- OK in Settings during a recording no longer restarts an audio device that had failed: its meter
  moved again, but the recording stayed silent until it was stopped. The device is tried again
  when the next recording or replay buffer starts, as before.
- With two obs-lite open, closing one no longer makes the other's recording go unrepaired if
  that one then stops partway (a crash, a power cut): saving its settings wrote over the
  recording the other one had just started.
- Volumes, mutes, the region, the webcam and the other choices made in the docks are saved
  within a second, not only when obs-lite closes: signing out or shutting down Windows with
  obs-lite open (in the tray, say) ends it without closing it, and they were lost.
- Linux: an empty or cut-short picture from the desktop (PipeWire before 1.4 sends empty ones;
  GNOME does when only the pointer moved) no longer closes obs-lite at once: it is skipped.
- Linux: recording a region on the GPU (VA-API) on GNOME records that region again; the whole
  screen or window was recorded, scaled down to the region's size.
- Linux: Settings › Audio lists the audio devices again when GStreamer's PipeWire plugin is
  installed (a native build): it offered only "Default", and a device chosen before was reset.
- Linux: every recording pipeline uses one VA-API display, as was meant: the sharing never took
  place, so each opened its own.
- Linux: listing the webcams no longer leaves the closed connection to the desktop's camera
  service on GStreamer's PipeWire device provider, which is shared by the whole process.

## [0.5.0] - 2026-10-25

### Added

- Recordings survive obs-lite or the PC stopping mid-recording (a crash, a power cut): the MP4 is
  written in fragments and keeps all but the last fraction of a second (about 0.3 s on Windows, up
  to 0.5 s on Linux). The next start turns such a recording into a regular MP4 and says so in the
  status bar. A normal stop still leaves a regular MP4, as before.

### Changed

- Windows: a window resized while recording is scaled down to fit the recording and centred,
  with black around it, instead of cropped or left in the corner. A smaller window is not
  enlarged, so it stays sharp.

### Fixed

- Windows: every recording left about 120 MB of memory behind, so obs-lite grew with each
  one (over 600 MB after five). The hardware encoder kept the GPU device of the recording, with
  its textures, until obs-lite closed; it is now shut down when the recording ends.
- With application audio on, desktop audio no longer includes that application as well: it is
  heard once instead of twice, and muting its channel silences it. Not when desktop audio is set
  to a specific output device.

## [0.4.1] - 2026-10-24

### Changed

- A newer version is announced in a dialog at start-up, with a button to its download page,
  instead of only a small link in the status bar (which stays). "Don't remind me of this version"
  keeps the dialog away until the next release.

## [0.4.0] - 2026-10-23

### Added

- Linux version, as a Flatpak (`obs-lite-0.4.0-linux-x86_64.flatpak`): the same interface,
  recording, pause, region, replay buffer, webcam, screenshots, tray icon and global hotkeys. The
  screen or window is chosen in the desktop's sharing dialog (PipeWire, so Wayland works), global
  hotkeys and the webcam go through the desktop, and encoding uses GStreamer (VA-API, NVENC or
  x264). The Flatpak has no network access. Not on Linux: application audio, hiding obs-lite from
  capture and the update notice.

### Changed

- Less CPU while idle: a silent window draws once a second instead of 15 times (it wakes as soon
  as there is sound), each new preview picture draws once instead of twice, and the preview is
  scaled about 40 % faster. Idle CPU fell from 7.4 % to about 4 % of one core on the test laptop.
- While the window is minimized, no preview pictures are made at all.

### Fixed

- Channels that together went over full scale (desktop audio and microphone both loud) were
  clipped, distorting the recording, while each meter looked fine. A limiter now lowers the
  volume at those moments, and the mixer shows *Mix at its limit: lower a volume*.

## [0.3.0] - 2026-10-18

### Added

- Update notice: at start-up obs-lite asks GitHub for the latest release and shows a link in the
  status bar if there is a newer one (Settings › General can turn this off).
- Application Audio Capture source: records the sound of one application, with its own mixer
  channel.
- MSI installer, alongside the portable zip: installs for the current user without administrator
  rights, adds *Obs Lite* to the Start menu and, optionally, to the desktop, and upgrades in place.
- Replay buffer: keeps the last 20 s (configurable) in memory and saves them to an MP4 on demand,
  from the Controls dock, the tray menu or a hotkey. It can run with or without a recording.

### Changed

- New encoding engine: obs-lite drives the Media Foundation H.264 and AAC encoders and the MP4
  writer itself instead of going through MediaTranscoder. Colour conversion and scaling run on the
  GPU's video processor; colours are BT.709 and signalled in the file; a keyframe every 2 s.
  Recording 1080p60 uses about 80 MB less memory.
- Without a usable hardware H.264 encoder, the Windows software encoder is used.

## [0.2.1] - 2026-10-17

The 0.2.0 release was withdrawn before its files were attached; 0.2.1 includes all of its
changes.

### Changed

- The preview is scaled to the size it is drawn at (up to the source's resolution) with area
  averaging, instead of to 640 pixels by picking one pixel per block, so it is no longer pixelated.

## [0.2.0] - 2026-10-17 [YANKED]

### Added

- English interface, following the Windows display language or chosen in Settings › General.
- Option to hide obs-lite from screen capture, like OBS Studio's (on by default).
- PNG screenshots of the source at full resolution: File menu, preview context menu or hotkey.
- Configurable global hotkeys, including taking a screenshot and muting Mic/Aux.
- Recording a region of the source, chosen by dragging on the preview.
- Microphone noise suppression (RNNoise).
- System tray icon showing the recording state, with an option to minimize to the tray.
- Webcam overlay (Video Capture Device source) in a chosen corner and size.

### Fixed

- Recordings no longer contain occasional black frames (about one every 15 s in 0.1.0, more
  with a webcam active) or half-drawn frames.

## [0.1.0] - 2026-10-16

### Added

- Screen recorder for Windows with an OBS Studio-like interface (preview, Sources, Audio Mixer and
  Controls docks, status bar, Settings dialog) in Spanish.
- Display and window capture through Windows Graphics Capture, with optional cursor.
- Hardware H.264 encoding to MP4 at a constant 30 or 60 fps, with optional downscaling to 1440p,
  1080p or 720p and three quality presets.
- Desktop audio and microphone capture, mixed into AAC, with per-channel volume, mute, meters and
  device selection.
- Pause and resume without gaps in the recording.
- Global hotkeys: `Ctrl+Alt+R` to start/stop and `Ctrl+Alt+P` to pause/resume.
- Settings saved in `%APPDATA%\obs-lite\settings.json`.
- `--selftest` command-line mode that records through the full pipeline and reports frame counts.
- Minimum supported Rust version: 1.95.
- Releases ship `THIRD-PARTY-LICENSES.html` with the licenses of the bundled crates.

[Unreleased]: https://github.com/25Dark25/ObsLite/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/25Dark25/ObsLite/compare/v0.9.13...v1.0.0
[0.9.13]: https://github.com/25Dark25/ObsLite/compare/v0.9.12...v0.9.13
[0.9.12]: https://github.com/25Dark25/ObsLite/compare/v0.9.11...v0.9.12
[0.9.11]: https://github.com/25Dark25/ObsLite/compare/v0.9.10...v0.9.11
[0.9.10]: https://github.com/25Dark25/ObsLite/compare/v0.9.9...v0.9.10
[0.9.9]: https://github.com/25Dark25/ObsLite/compare/v0.9.8...v0.9.9
[0.9.8]: https://github.com/25Dark25/ObsLite/compare/v0.9.7...v0.9.8
[0.9.7]: https://github.com/25Dark25/ObsLite/compare/v0.9.6...v0.9.7
[0.9.6]: https://github.com/25Dark25/ObsLite/compare/v0.9.5...v0.9.6
[0.9.5]: https://github.com/25Dark25/ObsLite/compare/v0.9.4...v0.9.5
[0.9.4]: https://github.com/25Dark25/ObsLite/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/25Dark25/ObsLite/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/25Dark25/ObsLite/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/25Dark25/ObsLite/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/25Dark25/ObsLite/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/25Dark25/ObsLite/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/25Dark25/ObsLite/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/25Dark25/ObsLite/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/25Dark25/ObsLite/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/25Dark25/ObsLite/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/25Dark25/ObsLite/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/25Dark25/ObsLite/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/25Dark25/ObsLite/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/25Dark25/ObsLite/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/25Dark25/ObsLite/releases/tag/v0.1.0
