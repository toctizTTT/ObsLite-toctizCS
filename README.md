# Obs Lite — Custom Edition (`toctizTTT`)

> **Bản custom bởi / Customized by:** [toctizTTT](https://github.com/toctizTTT)
> **Nguồn gốc / Upstream:** Dựa trên [25Dark25/ObsLite (`v1.0.0`)](https://github.com/25Dark25/ObsLite) (MIT License) — toàn bộ bản quyền phần mềm gốc thuộc về tác giả upstream.
> **Tải bản Windows 10/11 (x64) / Download:** [Releases (`v1.0.0-custom`)](https://github.com/toctizTTT/ObsLite-toctizCS/releases/latest) · Chỉ 1 file `.exe` (~9 MB), chạy ngay không cần cài thêm thư viện ngoài. Đã tắt thông báo tự cập nhật bản gốc để tránh ghi đè mất các tính năng custom.

<details open>
<summary><b>🇻🇳 Tiếng Việt — Bản tối ưu nhẹ máy & các tính năng custom thêm</b></summary>

Bản này được **tối ưu lại để chạy nhẹ CPU/RAM/GPU nhất khi vừa chơi game vừa bật Replay**, đồng thời bổ sung thêm nhiều tiện ích thiết thực để dùng hằng ngày dễ hơn:

### ⚡ Đã tối ưu lại cho việc chơi game
- **Nằm im dưới khay hệ thống (System Tray):** Khi bạn bấm ẩn hoặc thu nhỏ xuống góc phải màn hình, app tự tắt màn hình xem trước (Preview), ngừng kiểm tra cửa sổ nền và giảm tần suất chạy ngầm để nhường tối đa CPU/GPU cho game.
- **Ưu tiên nén bằng Card đồ họa (GPU):** Dùng NVENC (NVIDIA), QuickSync (Intel) hoặc AMF (AMD) với cơ chế đồng bộ trực tiếp không tốn vòng chờ CPU.
- **Cảnh báo nếu máy lỡ chạy bằng CPU:** Hiện rõ nhãn **`GPU`** (xanh) hoặc cảnh báo **`CPU Encoder`** (vàng) ở thanh dưới cùng và hiện thông báo ngay nếu driver không dùng được GPU — giúp bạn phát hiện kịp thời nguyên nhân tụt FPS.
- **Giảm copy khung hình & cấp phát bộ nhớ thừa:** Hạn chế sao chép lại ảnh màn hình khi đang quay ẩn dưới khay và tái sử dụng bộ nhớ đệm âm thanh.

### 🛠️ Các tính năng custom đã thêm

1. **Tự khởi động & chạy ẩn gọn gàng**
   - Bật **Start with Windows** để tự mở ở chế độ thu gọn (`--minimized`) không nháy cửa sổ lên màn hình.
   - Bấm nút **`X`** sẽ thu gọn xuống khay hệ thống thay vì tắt hẳn (chỉ thoát thật khi chọn **Exit** ở menu khay hoặc menu `File`).
   - Tùy chọn **tự bật Replay Buffer ngay khi mở app** (tự thử lại tối đa 3 lần nếu âm thanh/màn hình lúc mới khởi động máy chưa sẵn sàng).
   - *Ví dụ:* Mở máy lên, app tự chạy ngầm dưới góc phải và bật sẵn Replay Buffer. Bạn chỉ việc vào game chơi luôn, không cần mở OBS lên chỉnh tay mỗi lần.

2. **Instant Replay tùy biến sâu, 5 Profile cấu hình sẵn & Pop-up báo lưu không văng game**
   - **5 Profile cấu hình sẵn theo máy:** Chọn 1 chạm ngay trong tab `Replay Buffer` cho **Máy yếu (`540p30`)**, **TB yếu (`720p45`, mốc `i5-7200U + HD 620`)**, **Trung bình (`1080p60`)**, **Cận mạnh (`1080p60 HQ`)** và **Mạnh (`1440p60`)** — giữ nguyên thư mục lưu & phím tắt của bạn.
   - Chỉnh thời gian lưu từ **10 giây đến 15 phút**, có **giới hạn RAM tối đa** kèm số RAM ước tính để máy 8 GB không bị tràn bộ nhớ.
   - Chọn **thư mục lưu riêng**, tự đặt **tiền tố tên file** (ví dụ `Replay_`), tính năng **Quick-Save** (chỉ cắt lấy *N giây cuối* khi nhấn phím tắt) và tự chặn lưu nếu ổ cứng sắp đầy.
   - **Pop-up thông báo riêng:** Hiện ô vuông cạnh sắc nét ở góc màn hình (chọn được 4 góc, độ trễ tự tắt, bật nền mờ nhẹ hoặc nền đục, logo OBS Lite + `now`), **không cướp chuột hay bàn phím** khi đang chơi game.
   - *Ví dụ:* Bạn đặt Buffer dài 2 phút (tối đa 350 MB RAM) và Quick-Save 30 giây. Khi có pha hay, bấm phím tắt → góc màn hình hiện gọn `"Clip saved"` 2.5 giây rồi tắt, chuột và tâm ngắm trong game không bị khựng hay văng cửa sổ.

3. **Tab `Clips` xem, bảo vệ & cắt video ngay trong app**
   - Chuyển nhanh giữa `Studio` và `Clips` trên thanh trên cùng để xem lại các video trong thư mục lưu (lọc `Today`, `All Clips`, `Favorites`, tìm theo tên).
   - **Chống xóa nhầm clip yêu thích (★):** Video đã gắn sao sẽ bị khóa nút xóa trong app và **khóa luôn không cho xóa trực tiếp trong thư mục Windows** cho đến khi bạn bỏ sao.
   - **Cắt bớt đầu/cuối video giữ nguyên nét gốc:** Thanh timeline to rộng dễ kéo, có nút bấm nhanh **`[ Set Start`** / **`Set End ]`** tại đúng đoạn đang xem, lưu thành file mới hoặc ghi đè file gốc mà không cần cài thêm ffmpeg.
   - *Ví dụ:* Lưu nhầm đoạn clip dài 2 phút nhưng pha highlight chỉ nằm ở 15 giây cuối → sang tab `Clips` → bấm `Edit` → kéo hoặc bấm `[ Set Start` → lưu ra file 15 giây gọn nhẹ để gửi ngay cho bạn bè.

4. **Hình nền tùy chỉnh (Custom Background)**
   - Chọn ảnh cá nhân (`.png`, `.jpg`, `.jpeg`, `.webp`) làm nền cho giao diện kèm nút **Clear** để quay về nền tối mặc định.
   - Có thanh làm tối nền (**Overlay Dim**) để chữ và thanh âm lượng vẫn dễ nhìn, cùng 3 kiểu hiển thị: `Fill`, `Fit`, `Stretch` (ảnh chỉ nạp 1 lần nên không gây nặng máy).
   - *Ví dụ:* Đặt ảnh nền tối giản ưa thích rồi kéo Dim lên khoảng 65% để vừa đẹp giao diện vừa nhìn rõ từng cột âm thanh.

5. **Tiếng Việt dễ dùng, chú thích `( ! )` & Tab `Advanced`**
   - Thêm ngôn ngữ **Tiếng Việt** giữ nguyên các từ kỹ thuật quen thuộc (`Bitrate`, `FPS`, `Replay Buffer`, `NVENC`...) để không bị rối.
   - Rê chuột vào vòng tròn **`( ! )`** cạnh mỗi mục hoặc tên tab Settings để xem giải thích ngắn gọn xem nút đó dùng để làm gì.
   - Tab **`Advanced`** cho phép chọn trực tiếp card xuất hình, Bitrate video/audio, Keyframe, `VBR`/`CBR`/`CQP`, độ ưu tiên tiến trình và bật log lỗi `encoder.log`.

</details>

<details open>
<summary><b>🇬🇧 English — Performance Re-optimization & Custom Features</b></summary>

This custom build is **re-optimized to keep CPU, RAM, and GPU overhead minimal while gaming with Replay Buffer active**, plus extra quality-of-life tools for everyday use:

### ⚡ Optimized for Gaming & Low Overhead
- **Near-zero idle work in System Tray:** When minimized or hidden to the tray, Obs Lite pauses preview rendering, skips background window scans, and slows UI wakeups so your game keeps full CPU/GPU resources.
- **Hardware GPU Encoding First:** Uses NVENC (NVIDIA), QuickSync (Intel), or AMF (AMD) with event-driven GPU sync (no CPU spin-polling loop per frame).
- **Clear `GPU` / `CPU Encoder` Indicator:** Shows whether hardware encoding is active on the bottom bar and warns you immediately if it ever falls back to CPU software encoding.
- **Fewer Texture Copies & Allocations:** Throttles redundant full-screen captures while hidden in the tray and reuses WASAPI audio buffers cleanly.

### 🛠️ Added Custom Features

1. **Clean Startup, Close-to-Tray & Auto Instant Replay**
   - **Start with Windows:** Launches minimized straight to the system tray (`--minimized`) without flashing a window on screen.
   - **Close to tray:** Clicking `X` hides to the tray instead of exiting (use **Exit** in tray or `File` to close completely).
   - **Auto-start Replay Buffer:** Automatically turns on Replay Buffer at startup (with 3 gentle retries if audio/display isn't ready right after boot).
   - *Example:* Turn on your PC and launch straight into a game — Obs Lite is already quietly waiting in the tray with Replay Buffer armed.

2. **Flexible Instant Replay, 5 Hardware Profiles & Game-Safe Pop-up Notification**
   - **5 Built-in Hardware Profiles:** One-click presets in `Replay Buffer` settings for **Low-end (`540p30`)**, **Lower-Mid (`720p45`, `i5-7200U + HD 620` baseline)**, **Mid-Range (`1080p60`)**, **Near High (`1080p60 HQ`)**, and **High-End (`1440p60`)** — keeps your folders and hotkeys intact.
   - Set buffer length from **10 seconds to 15 minutes**, plus a **Max RAM limit** with live RAM estimate (great for 8 GB systems).
   - Custom **Replay folder**, **filename prefix** (e.g. `Replay_`), **Quick-Save** (save only the last *N seconds* on hotkey), and **Low-Disk Guard**.
   - **Sharp-corner Pop-up Toast:** Clean corner notification (4 corners, adjustable duration, toggleable soft blur or solid dark background, OBS Lite badge + `now`) that **never steals mouse/keyboard focus** in full-screen games (red border if saving fails).
   - *Example:* Keep a 2-minute buffer capped at 350 MB RAM and Quick-Save set to 30 seconds — hit your hotkey mid-match and see a quick `"Clip saved"` toast without any alt-tab or stutter.

3. **Built-in `Clips` Gallery, Favorite Lock & Lossless Trimmer**
   - Switch between `Studio` and `Clips` from the top bar to browse recorded clips (`Today`, `All Clips`, `Favorites`, search by name).
   - **Protected Favorites (★):** Starred clips cannot be deleted by accident in the app **or inside the Windows folder** until you unstar them.
   - **Lossless Clip Trimmer:** Large easy-to-grab trim bar with **`[ Set Start`** / **`Set End ]`** quick buttons at the current frame; exports cleanly without re-encoding or needing external tools.
   - *Example:* Saved a 2-minute clip when only the final 15 seconds mattered? Open `Clips` → click `Edit` → set the start point → export a crisp 15-second clip ready to share.

4. **Custom Background Wallpaper**
   - Pick any `.png`, `.jpg`, `.jpeg`, or `.webp` image with a **Clear** button, **Overlay Dim** slider for readability, and **Fill / Fit / Stretch** modes (loaded once into GPU texture, zero per-frame decoding).
   - *Example:* Set a dark wallpaper and raise Overlay Dim to ~65% so your Audio Mixer bars stay easy to read.

5. **Vietnamese UI, `( ! )` Help Badges & `Advanced` Tab**
   - Full **Vietnamese** interface while keeping familiar OBS/video terms intact.
   - Hover the **`( ! )`** badge beside settings or any Settings tab for a plain explanation of what each option does.
   - **`Advanced`** tab with real backend controls: GPU encoder selection, Video/Audio Bitrate, Rate Control (`VBR`/`CBR`/`CQP`), Keyframe Interval, Preset, Process Priority, and `encoder.log` diagnostics.

</details>

---

# Obs Lite (Upstream README)

[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/17716/badge)](https://www.bestpractices.dev/projects/17716)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/25Dark25/ObsLite/badge)](https://scorecard.dev/viewer/?uri=github.com/25Dark25/ObsLite)

Lightweight screen recorder for Windows and Linux (macOS experimental), a small alternative to OBS Studio for recording:
on Windows a single ~8 MB `.exe`, on Linux a ~4 MB Flatpak, with no bundled browser. The interface
follows OBS Studio, so OBS users find everything where they expect it.

**Website and downloads: <https://25dark25.github.io/ObsLite/>** (in the same 11 languages as the app)

> **Obs Lite is an independent project.** It is not affiliated with, endorsed by or sponsored by
> the OBS Project or OBS Studio. "OBS" and "OBS Studio" are trademarks of their respective owners.

**Contents:** [Obs Lite vs OBS Studio](#obs-lite-vs-obs-studio) ·
[Requirements](#requirements) ·
[Quick start](#quick-start) ·
[Interface](#interface) ·
[Features](#features) ·
[Linux](#linux) ·
[macOS (experimental)](#macos-experimental) ·
[Configuration](#configuration) ·
[Known limitations](#known-limitations) ·
[Verifying a release](#verifying-a-release) ·
[Code signing policy](#code-signing-policy) ·
[Development](#development) ·
[Privacy](#privacy) ·
[Security](#security) ·
[License](#license)

<img src="docs/images/main-window.png" alt="Obs Lite recording: the preview, the Sources, Audio Mixer and Controls docks, and the timer" width="838">

<img src="docs/images/record.webp" alt="Start Recording, a few seconds of recording, Stop Recording and the saved file" width="838">

| Windows | Idle (preview + audio) | Recording 1080p60 + audio |
|---|---|---|
| Private memory | ~80 MB | ~200 MB |
| CPU (16 threads) | ~0.3 % | ~1.5 % |

<details>
<summary>How it was measured</summary>

Measured on Windows 11 on a laptop with an RTX 4060 GPU, encoding on its Intel integrated GPU
(Quick Sync), without a webcam, idle on a still screen and recording with the window open; your
numbers will vary. About 15 MB of the recording figure is the converted frames the encoder is
reading; if it briefly falls behind, up to about 22 MB more is set aside so that it does not drop
frames.

</details>

| Linux | Idle (preview + audio) | Recording 1080p60 + audio |
|---|---|---|
| Memory (PSS) | ~115 MB | ~225 MB |
| CPU (16 threads) | ~0.2 % | ~0.7 % |

<details>
<summary>How it was measured</summary>

Measured with the Flatpak on Pop!_OS 24.04 (COSMIC, Wayland) on the same laptop, recording the
whole screen with VA-API on its Intel GPU, without a webcam; memory is the proportional set size of
every process in the Flatpak's sandbox. With VA-API (Intel, AMD) each frame stays on the GPU, as on
Windows. With NVENC or a software encoder it is still copied and converted on the CPU, which costs
more.

</details>

## Obs Lite vs OBS Studio

Obs Lite does one thing, record, and leaves out what it would need a much larger program for.

| | Obs Lite | OBS Studio |
|---|---|---|
| Windows installer: download / on disk | 3.3 MB / 8.3 MB | 185 MB / 588 MB |
| Windows, idle: memory / CPU (one core) | 89 MB / 3.2 % | 238 MB / 15.7 % |
| Windows, recording 1080p60: memory / CPU (one core) | 198 MB / 19 % | 477 MB / 18 % |
| Record the screen or a window, with desktop audio and microphone | ✓ | ✓ |
| Replay buffer | ✓ | ✓ |
| Recording kept after a crash | ✓ (fragmented MP4, repaired at the next start) | ✓ (MKV, or hybrid MP4) |
| Microphone noise suppression | ✓ (RNNoise) | ✓ (RNNoise, Speex, NVIDIA) |
| Separate audio tracks | each source, plus the mix | up to 6, chosen per source |
| Webcam | one, anywhere, any size | any number, anywhere |
| Region of the source | ✓ | ✓ (crop filter) |
| Scenes, several sources, filters, transitions | — | ✓ |
| Streaming | — | ✓ |
| Plugins, browser source | — | ✓ |
| Formats | H.264 + AAC in MP4 | H.264, HEVC, AV1… in MP4, MKV, MOV… |
| Interface languages | 11 | many |

Obs Lite uses less than half the memory and much less CPU idle; recording, about the same CPU.
These figures come from a separate test, with a window changing colour on the screen, and give the
CPU as a share of one core (100 % is one core fully busy); the tables at the top give it as a share
of all 16 threads. That is why the two sets of figures differ.

<details>
<summary>How it was measured</summary>

Measured on 2026-12-14 on the Windows laptop above (Intel Core i7-13620H), Obs Lite 0.9.11 and
OBS Studio 33.0.3, 3 runs each, alternating: the private memory and CPU time of all of each app's
processes over 15 s, with the window open and a window changing colour on the screen, desktop
audio on, idle with the preview and then recording the whole 1920×1080 screen at 60 fps, 12 Mbit/s,
a keyframe every 2 s and no B-frames. OBS Studio renders on the RTX 4060 and records with NVENC,
its default on this laptop (its Quick Sync encoder does not start here: `MFX_ERR_NOT_FOUND`); Obs
Lite records with Quick Sync on the Intel GPU that drives the screen. The sizes are the installers
and the files each puts on disk (for OBS Studio, its portable zip unpacked).

</details>

> **Status: stable (1.0.0).** Obs Lite has been tested on Windows on a single machine
> (Windows 11, laptop with Intel and NVIDIA GPUs) and, on Linux, in virtual machines (Ubuntu
> 26.04, GNOME; Linux Mint 22.3, Cinnamon) and on a laptop (Pop!_OS 24.04, COSMIC, Intel and
> NVIDIA GPUs); see [docs/TESTING.md](docs/TESTING.md) for what was and was not verified. It
> has not had any security audit or independent code review. Most of the code was written with an
> AI coding assistant (Claude Code) and then built and tested as described there.
> It is not affiliated with the OBS Project and contains no OBS code.

## Requirements

- Windows 10 version 2004 or later, or Windows 11. A user reports hours of recording on Windows 10
  22H2 without problems. There, Window Capture shows a yellow border around the captured window on
  screen (not in the recording), which apps can't remove; not while the window fills its screen (a
  game in full screen), nor with Display Capture. The N and KN editions of Windows need the Media
  Feature Pack to record (Settings › Optional features).
- A GPU with a working driver (NVIDIA, Intel or AMD). Its hardware H.264 encoder is used; without
  one, the Windows software encoder takes over (more CPU). Tested: Intel Quick Sync, and the
  software encoder.
- Linux: Flatpak and PipeWire, and either a desktop with the screen-sharing portal (GNOME, KDE
  Plasma and most Wayland desktops) or an X11 session, such as Cinnamon, MATE or Xfce on Linux
  Mint. Tested: GNOME 50 on Wayland with the x264 software encoder, COSMIC (Pop!_OS 24.04) with
  Intel VA-API, and Linux Mint 22.3 Cinnamon on X11 in a virtual machine.
- macOS: experimental, built from source only (see [Development](#development)), with no signed
  app. Tested only on macOS 27 on Apple silicon; see [macOS](#macos-experimental) for what was
  and was not tested.

## Quick start

1. Download from [Releases](https://github.com/25Dark25/ObsLite/releases) and
   [verify](#verifying-a-release) either:
   - `obs-lite-X.Y.Z-windows-x64.msi`, the installer: it needs no administrator rights, installs
     to `%LOCALAPPDATA%\Programs\obs-lite`, adds *Obs Lite* to the Start menu and, if you tick the
     box, to the desktop, and opens it when you click *Finish* (untick *Open Obs Lite* to not).
     A newer `.msi` upgrades it in place; uninstall it from *Settings › Apps*.
   - `obs-lite-X.Y.Z-portable-windows-x64.zip`, the portable version: unzip it anywhere and run
     `obs-lite.exe`. There is nothing to install. To keep its settings in that folder too, see
     [Configuration](#configuration).
   - `obs-lite-X.Y.Z-linux-x86_64.flatpak`, for Linux. Install it with
     `flatpak install --user obs-lite-X.Y.Z-linux-x86_64.flatpak` (it fetches the runtime from
     Flathub the first time) and start *Obs Lite* from the applications menu. A newer bundle
     installs over it.
   - **Arch Linux** (unofficial community repository, [obslite-arch](https://github.com/jaweed3/obslite-arch)):
     add the repository to `/etc/pacman.conf` and install with `sudo pacman -Syu obs-lite`
     (no Flatpak runtime required).
2. Press *Start Recording* (*Iniciar Grabación* in Spanish), or `Ctrl+Alt+R`. By default it
   records the main display and desktop audio at 60 fps to your *Videos* folder.
   On Linux, the desktop first asks which screen or window to share.

## Interface

Same layout as OBS Studio and its dark *Yami* palette, with OBS's wording
(in the system's language, on Linux its locale; change it in Settings › General):

- **Preview** on top and, below it, the **Sources**, **Audio Mixer** and **Controls** docks.
  Right-click the preview to take a screenshot, or untick *Enable Preview* to stop drawing it:
  with something moving on the screen, Obs Lite then uses about a third less CPU while the
  window is open.
- **Sources**:
  - *+ Add Source* (also a button on the empty preview): *Display Capture*, *Window Capture*,
    *Application Audio Capture* (the sound of one application, with its own mixer channel) or
    *Video Capture Device* (a webcam shown on the recording).
  - Drag the webcam on the preview to move it, or its corner to resize it, also while recording;
    it stays there.
  - Click a source (or right-click it) for its options: capture the cursor, *Stretch to 16:9* to
    fill the 16:9 frame with a narrower source, and *Select Region…* to record only part of a
    display or window (with a region selected, Stretch does nothing); remove the application
    audio or the webcam.
- **Audio Mixer**: desktop audio and *Mic/Aux*, each with a stereo meter that holds its peaks, a
  volume slider with its level in dB (100 % in the middle, up to +12 dB for a quiet source; it
  moves only when dragged by its handle, and a double click goes back to 100 %), and a mute
  button (mute also works while recording). If the
  channels together go over the maximum, a limiter lowers the volume at those moments instead of
  letting it distort, and the mixer says so.
- **Controls**: *Start Recording* (with a pause button next to it while recording), *Start Replay
  Buffer* (with a *Save Replay* button next to it while it runs), *Settings* and *Exit*.
- **Settings**: *General* (language, minimize to tray, notifications, hide Obs Lite from capture,
  update check at start-up), *Output* (recording path and quality, separate audio tracks, maximum
  replay time), *Audio* (devices, microphone noise suppression), *Video* (scaled output
  resolution, FPS and preview FPS) and *Hotkeys* (click a field and press the combination). *OK*
  applies, *Cancel* discards.
- **Status bar**: messages (a saved file with a *Show in folder* link), CPU usage, dropped frames
  and the recording indicator with elapsed time, which the window title shows too while recording.
  Next to it, the recording's size and the free space on its disk, in yellow below 5 GB.
- **Help** menu: *Check for updates…* (Windows), *Report a bug* and the version.
- **File**: *Take Screenshot*, *Show Recordings* and *Export Settings*, which saves a copy of the
  settings wherever you choose (see [Configuration](#configuration)).
- **System tray icon**: grey when idle, in colour while recording, half transparent while only the
  replay buffer runs. Its menu starts/stops and pauses recording, starts/stops the replay buffer,
  saves a replay, takes a screenshot, shows the window or exits; a left click shows the window.

## Features

- **Display or window capture**, with or without the cursor, through the same Windows APIs as
  OBS Studio: a display is duplicated (DXGI Desktop Duplication), which also records a game in
  exclusive full screen; windows go through Windows Graphics Capture, and a window that fills its
  screen alone (a game in full screen) is recorded by duplicating that screen.
- **Desktop audio + microphone** mixed together, with volume, mute, meters and device selection.
- **Separate audio tracks** for editing (Settings › Output, off by default): each source on its
  own track at its volume (Desktop Audio, Mic/Aux, then the application), and the mix as the last
  track. Players play the mix: Windows' players take the last track, and most others the one
  marked as the default, which is the mix. Each extra track is another AAC encoder (192 kbps).
- **Application audio**: the sound of a single application (and its child processes), e.g. a game
  without Discord, as its own mixer channel; desktop audio then leaves that application out, so it
  is heard once. Needs Windows 10 version 2004 or later.
- **H.264 + AAC** to MP4, which plays everywhere: the GPU's hardware encoder (NVENC / Quick Sync /
  AMF through Media Foundation), or the Windows software encoder if the GPU has none. A keyframe
  every 2 s; BT.709 colours, signalled in the file.
- **Recordings survive a crash**: the MP4 is written in fragments, so if Obs Lite or the PC stops
  mid-recording (a crash, a power cut) the file keeps all but the last fraction of a second, and
  the next time Obs Lite starts it turns that file into a regular MP4. A normal stop leaves a
  regular MP4.
- **Constant frame rate** (30, 60 or 120 fps), suitable for video editors. When the screen does not
  change the last frame is repeated; when the machine falls behind, slots are skipped and reported
  as dropped frames. 120 is for screens of 120 Hz or more; sizes that H.264 cannot take at 120,
  such as 4K, are recorded at 60.
- **Pause and resume** without gaps: paused time never reaches the file, in video or audio.
- **Replay buffer**, like OBS's: keeps the last 20 s (5–600, in Settings › Output) in memory, already
  encoded, and *Save Replay* writes them to a new MP4 (`Replay 2026-10-18 17-43-13.mp4`, or
  `Repetición …` in Spanish). It can run on its own or together with a recording; a recording
  started while it runs begins at once, on a forced keyframe. When it stops by itself (the captured
  window was closed), what it held can still be saved. Memory: what the quality preset
  encodes in that time, about 30 MB for 20 s at 1080p60 medium.
- **Hardware scaling** to 1440p, 1080p or 720p (downscale only, aspect ratio preserved).
- **Region recording**: drag a rectangle on the preview to record only that part (cropped on the GPU).
- **Webcam overlay** (picture-in-picture) anywhere and at any size, placed by dragging it on the
  preview, also while recording, and kept for the next start.
- **Screenshots** as full-resolution PNG, with the region and webcam applied.
- **Microphone noise suppression** with RNNoise, like OBS's filter.
- **Configurable global hotkeys** for start/stop, pause/resume, the replay buffer, saving a replay,
  screenshot, muting Mic/Aux and push-to-talk (Mic/Aux heard only while the hotkey is held; on
  Windows it can be Ctrl, Alt, Shift or Caps Lock alone), from any application, each with an
  optional second combination. Defaults: `Ctrl+Alt+R` and `Ctrl+Alt+P`.
- **Hidden from capture**: like OBS's option, the Obs Lite window never appears in recordings or
  in its own preview.
- **System tray icon**, with an option (Windows) to minimize to the tray.
- **Interface in English, Spanish, German, French, Italian, Polish, Brazilian Portuguese, Russian,
  Japanese and Chinese** (Simplified and Traditional). Brazilian Portuguese was translated by a
  user; all the others but English and Spanish are machine translations, so corrections are
  welcome: each language is one file in [src/i18n/](src/i18n/). Japanese and Chinese use the
  system's font for those characters (on Linux, found with fontconfig); without one, Obs Lite shows
  in English and says why. On Windows the whole interface uses the system's font, Segoe UI.
- **Update notice**: at start-up it asks GitHub for the latest release and, if there is a newer
  one, says so in a dialog and in the status bar. Nothing is downloaded unless asked; Settings ›
  General turns the start-up check off.
  - The dialog links to the [website](https://25dark25.github.io/ObsLite/), which offers the same
    kind of file: the installer if Obs Lite was installed with it, otherwise the portable zip.
  - A copy installed with the installer also offers *Update now*, with *Web* next to it for the
    website: it downloads the new installer, checks it against its SHA-256 published by GitHub,
    closes, installs it with only a progress bar and opens again. Not while recording or while
    the replay buffer runs.
  - *Don't remind me* stops the dialog until the next release; the status-bar link opens it again.
  - *Help › Check for updates…* (Windows) checks again, even with the start-up check off, and
    reports a failed check or that the app is up to date. It also shows a release you skipped.
- Sharp preview at 5 fps (up to 30 in Settings › Video, which uses more CPU; recordings are not
  affected): frames are scaled down to the size the preview is drawn at, averaging every pixel,
  so text stays legible. The webcam in the preview follows the same rate; it is recorded at its
  own.

## Linux

The same interface and recordings, with what Linux desktops allow:

- **Screen or window**: *Sources › + Add Source › Screen or Window Capture…* asks the desktop,
  which shows its sharing dialog. With *Remember this decision* ticked it asks only once; choosing the source
  again asks again. Works on Wayland and X11 (through PipeWire).
- **Display Capture on X11**: in an X11 session each monitor is listed in *Sources › + Add Source ›
  Display Capture* and read directly, without a dialog, also where the desktop has no screen-sharing
  portal (Cinnamon, MATE, Xfce). It is the first source on a new installation there. X11 does
  not say when the picture changes, so it is read at the recording's frame rate, and at the
  preview's while not recording.
- **Global hotkeys** go through the desktop, which keeps them: Obs Lite proposes its combinations
  and GNOME asks to confirm them; they can be changed in the system's keyboard settings.
  Push-to-talk needs a desktop that tells when a shortcut is let go; otherwise Mic/Aux stays on
  after the first press.
- **Webcam**: the desktop asks for permission the first time a camera is chosen.
- **Encoding** with GStreamer: VA-API (Intel/AMD) or NVENC if the GPU has them, otherwise x264.
  With VA-API the desktop's frames go to the encoder without leaving the GPU, the region and the
  webcam included.
- **Not on Linux**: application audio, minimizing to the tray, hiding Obs Lite from capture
  (Wayland cannot keep a window out of a capture) and the update notice. So a capture of the whole screen shows Obs Lite, with
  its preview inside itself; capture a window instead, or minimize Obs Lite while recording.
- **Privacy**: the Flatpak has no network access. It can use the display, the GPU, the sound
  server (desktop audio and the microphone; there is no portal for desktop audio) and the *Videos*
  folder; the screen, the webcam, hotkeys and any other folder go through the desktop, which
  asks. The full list, with the reason for each, is in
  [the manifest](packaging/flatpak/io.github._25Dark25.ObsLite.yml).

## macOS (experimental)

Experimental and built from source only: there is no signed or notarized app and no macOS
release. macOS support is maintained by [DavidsonRafaelK](https://github.com/DavidsonRafaelK);
please mention them in macOS issues, as the project's maintainer has no Mac to check them on.

To install it, paste this in *Terminal*. It installs the Xcode Command Line Tools (macOS asks
first) and Rust when they are missing, builds the latest release (about 5 to 15 minutes, with
3 GB of free disk space) and puts *Obs Lite* in *Applications*. Run it again to update:

```sh
curl -fsSL https://raw.githubusercontent.com/25Dark25/ObsLite/main/packaging/macos/install.sh | sh
```

Built on the Mac itself, the app is not quarantined, so it opens without a Gatekeeper warning
although it is not notarized. It is signed ad hoc, which macOS ties to one build, so after each
update it asks again for the Screen Recording, Camera and Microphone permissions. To remove it,
delete *Obs Lite* from *Applications* and `~/Library/Application Support/obs-lite` (its
settings), and run `rustup self uninstall` if Rust is not used for anything else.

Native, without GStreamer: ScreenCaptureKit captures displays, windows and desktop audio,
VideoToolbox encodes H.264 and AudioToolbox AAC, written to the same fragmented MP4 that is
repaired after a crash.

- **Tested**, on macOS 27 on a MacBook Air (M4): Display and Window Capture, desktop audio, the
  built-in microphone and camera, regions, pause, the replay buffer, the preview, screenshots and
  recording from the interface.
- **Not tested yet**: *Application Audio Capture*, global hotkeys, the menu-bar icon's menu, other
  microphones and cameras, the message when microphone access is denied, Intel Macs, and macOS
  14, 15 and 26. It uses ScreenCaptureKit calls from macOS 14, so it does not run on older
  versions.
- **Permissions**: the first capture asks for *Screen Recording* (*System Settings › Privacy &
  Security*); macOS then wants Obs Lite opened again.
- **Not on macOS yet**: *Stretch to 16:9*, minimizing to the tray, hiding Obs Lite from capture (a capture of the whole
  display shows Obs Lite; capture a window instead, or minimize it), push-to-talk on a key alone
  and the update notice.

## Configuration

Everything is set from the interface (*Settings* and the docks) and saved in
`%APPDATA%\obs-lite\settings.json` (on Linux,
`~/.var/app/io.github._25Dark25.ObsLite/config/obs-lite/settings.json` for the Flatpak, and
`~/.config/obs-lite/settings.json` for a build installed some other way, such as the Arch
package; on macOS, `~/Library/Application Support/obs-lite/settings.json`). Delete that file to go back to the defaults: main display,
cursor captured, desktop audio on, microphone off, 60 fps, native resolution, medium quality,
output to the *Videos* folder, hotkeys `Ctrl+Alt+R` and `Ctrl+Alt+P`, Obs Lite hidden from capture,
notifications off, preview on, update check on, 20 s replay buffer.

*File › Export Settings* saves a copy of the settings in use wherever you choose, as a backup or
to take them to another copy of Obs Lite. To make the portable version fully portable, for example
on a USB drive, save it as `settings.json` next to its `obs-lite.exe` (the portable version opens
that folder in the save window). From its next start, that copy keeps its settings there and leaves
`%APPDATA%` alone. Without that file nothing changes. The folder must be one Obs Lite can write to,
so not *Program Files*.

With *Show notifications* on (*Settings › General*), a notification says when a recording, a replay
or a screenshot has been saved or could not be, and when the replay buffer stopped by itself. On
Windows the app then registers its name for notifications in
`HKCU\Software\Classes\AppUserModelId\io.github.25Dark25.ObsLite`; uninstalling removes it, and
with the portable version it can be deleted by hand. On Windows, a hotkey that starts or stops the
recording or the replay buffer, or that could not do what it was pressed for (with the reason),
also shows a small notice at the top of the screen for two seconds, kept out of every capture (a
notification there would end up in a recording of the screen).

Recordings are named after their start time (`2026-10-16 13-45-02.mp4`) and screenshots likewise
(`Screenshot 2026-10-16 13-45-02.png`, or `Captura …` in Spanish).

## Known limitations

### General

- The hardware encoder takes 0.2–1 s to start; that span is not recorded (the status bar shows
  *Starting…*).
- Until Obs Lite starts again, a recording cut short by a crash or a power cut is a fragmented
  MP4: it plays, but some players show no duration and some editors may not open it.
  `ffmpeg -i in.mp4 -c copy out.mp4` turns it into a regular MP4 too.
- One display or window source plus an optional webcam. No streaming, scenes, video filters or other
  codecs: Obs Lite only records.
- A window resized while recording keeps the recording's size: on Windows it is scaled down to
  fit (never up, so a smaller window stays sharp) and centred, with black around it; on Linux it
  is cropped or padded with black, except with *Stretch to 16:9* and a GPU, where it stays
  stretched to the frame.
- On a laptop with two GPUs the image is captured, and so encoded, on the GPU driving the display
  (usually the integrated one).
- A replay starts at a keyframe (one every 2 s), so it is up to 2 s longer than the maximum
  replay time.
- Noise suppression downmixes the microphone to mono.
- Hotkeys need Ctrl or Alt (F-keys excepted), and are off while Settings is open, except during a
  recording or while the replay buffer runs.

### Windows

- While the Windows session is locked, Windows delivers no new frames.
- A PC without a GPU driver (for example a virtual machine without graphics acceleration) cannot
  record: colour conversion needs the GPU's video processor.
- Push-to-talk can also be Ctrl, Alt, Shift or Caps Lock alone; while it is, Obs Lite is told of
  every key press (it looks only at that key), as Windows has no other way to watch a key alone.
  The key still does what it does in Windows: Caps Lock turns capitals on and off, Alt let go by
  itself selects the menu of the program in front, and Shift can bring up Sticky Keys or Filter
  Keys. On Left Ctrl, push-to-talk turns on about 40 ms late: Obs Lite waits to tell it from AltGr.
- With desktop audio set to a specific output device (not *Default*), desktop audio still includes
  the application captured on its own, so that application is heard twice. The application is
  chosen among applications with a window and found again by executable name; if it starts after
  Obs Lite, its audio is picked up when the recording starts.
- Minimize to tray keeps the window minimized and removes its taskbar button (a hidden window would
  stop handling hotkeys); it still appears in Alt+Tab.
- Neither the executable nor the installer has an Authenticode signature (they are signed with
  OpenPGP instead), so Windows SmartScreen may warn before running them the first time and the
  installer shows an unknown publisher.
- The installer is per user: each Windows account that wants Obs Lite installs it. Uninstalling
  keeps the settings in `%APPDATA%\obs-lite`.

### Linux

- The Flatpak bundle is not updated by `flatpak update`, and with no network access there is no
  update notice; new versions are on the Releases page.
- A folder outside *Videos* can only be chosen with *Browse*, which grants access to it.
- Tested on GNOME in a virtual machine without a GPU, where the window is drawn in software (about
  6 % of a CPU core while idle and silent, more while the meters move), and on COSMIC with Intel
  VA-API. KDE Plasma, GNOME on X11, AMD and recording with NVENC have not been tested.
- Cinnamon, MATE and Xfce (Linux Mint and others) have no screen-sharing or global-shortcuts
  portal: the screen is captured with *Display Capture* (X11), but windows cannot be captured on
  their own and hotkeys do not work there; the status bar says so. Seen on Linux Mint 22.3
  Cinnamon in a virtual machine.
- COSMIC (Pop!_OS 24.04): its screen-sharing portal crashes now and then (a COSMIC bug).
  Obs Lite shares the screen again by itself; a recording keeps going, with the picture frozen
  for under a second. COSMIC has no global-shortcuts portal yet, so hotkeys do not work there (the
  status bar says so at start-up).

## Verifying a release

Each release zip, installer and Flatpak bundle has a detached signature (`.asc`) made with this
OpenPGP key:

```
A7FC EDEA D7E6 C343 7312  284A 442D A687 E0FF 73EE
```

1. Import the key and check that the fingerprint matches the one above **and** the one published
   in at least one other independent place (for example <https://github.com/25Dark25.gpg>):

   ```sh
   curl -sL https://github.com/25Dark25.gpg | gpg --import
   gpg --fingerprint A7FCEDEAD7E6C3437312284A442DA687E0FF73EE
   ```

2. Verify the signature of the zip (or, the same way, of the `.msi` or the `.flatpak`):

   ```sh
   gpg --verify obs-lite-1.0.0-portable-windows-x64.zip.asc obs-lite-1.0.0-portable-windows-x64.zip
   ```

   The output must say `Good signature` and show the fingerprint above.

3. Optionally, compare the file's SHA-256 with the one in the release notes:
   `sha256sum obs-lite-1.0.0-portable-windows-x64.zip`, or on Windows
   `Get-FileHash obs-lite-1.0.0-portable-windows-x64.zip -Algorithm SHA256`.

Releases after 0.8.0 also have a build provenance attestation from GitHub for each file. It shows
that the file was built by this repository's *Release build* workflow, and from which commit. With
the [GitHub CLI](https://cli.github.com/):

```sh
gh attestation verify obs-lite-<version>-portable-windows-x64.zip -R 25Dark25/ObsLite
```

Releases after 0.9.9 also have that attestation as a file, `obs-lite-<version>.sigstore.json`,
to verify without asking GitHub for it (add `--bundle obs-lite-<version>.sigstore.json` to the
command above), and an SBOM in CycloneDX format for each system (`*.cdx.json`): the crates
compiled into the program, with their versions, licenses and hashes.

`gpg` ships with [Gpg4win](https://gpg4win.org/) and with Git for Windows.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

- Committers and reviewers: [25Dark25](https://github.com/25Dark25). Pull requests from others
  are reviewed before merging, including changes to the workflows and build files.
- Approvers: [25Dark25](https://github.com/25Dark25).

Once signing starts, only `obs-lite.exe` and the MSI installer are signed, and only when built by
[`release-build.yml`](.github/workflows/release-build.yml) on GitHub's hosted runners from `main`.
Every signing request is approved by hand. Windows shows *SignPath Foundation* as the publisher.

Privacy policy: see [Privacy](#privacy). Obs Lite collects no data and has no telemetry. Its only
automatic network request is the update check at start-up, on by default, which asks GitHub for the
latest version and can be turned off in *Settings › General*.

## Development

Before a pull request, see [CONTRIBUTING.md](CONTRIBUTING.md).

Requires Rust 1.95 or later and the MSVC Build Tools with the Windows SDK (used to embed the icon).

```powershell
cargo build --release
.\target\release\obs-lite.exe
```

On Linux, the Flatpak is built from the repository root with `flatpak-builder` and the Flathub
remote (the build has no network, so the crates are vendored first):

```sh
cargo vendor --locked vendor > /dev/null
flatpak-builder --user --install-deps-from=flathub --force-clean --install \
  build-flatpak packaging/flatpak/io.github._25Dark25.ObsLite.yml
```

A build outside Flatpak needs the GStreamer development files, and a desktop entry named
`io.github._25Dark25.ObsLite.desktop` in `~/.local/share/applications` for global hotkeys (the
desktop identifies apps by it; `packaging/flatpak` has one). Ubuntu/Debian package names:

```sh
sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev   # to build
sudo apt install gstreamer1.0-pipewire gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
  gstreamer1.0-plugins-ugly gstreamer1.0-libav     # to record: VA-API, NVENC, x264, AAC, MP4
cargo build --release
```

It uses the first H.264 encoder that is installed and encodes a test picture: VA-API (Intel/AMD),
NVENC, x264, then OpenH264.

On macOS only Rust and the Xcode Command Line Tools (`xcode-select --install`) are needed (the
[macOS section](#macos-experimental) has one command that installs them and builds the app).
`packaging/macos/bundle.sh` builds `target/release/Obs Lite.app`, signed ad hoc so that macOS
remembers its permissions (`--universal` builds one for Apple silicon and Intel, though the
Intel half is not tested; it needs `rustup target add x86_64-apple-darwin`):

```sh
cargo build --release
packaging/macos/bundle.sh
open "target/release/Obs Lite.app"
```

A bare `target/release/obs-lite` also runs: its Info.plist (the permission texts) is embedded in
the executable, and macOS then asks for the permissions on behalf of the terminal it runs from.

`--selftest` records the primary display plus desktop audio through the same pipeline as the app:

```powershell
.\target\release\obs-lite.exe --selftest 6 test.mp4            # 6 s at 1080p60
.\target\release\obs-lite.exe --selftest 6 test.mp4 pause 720  # pauses the middle third, 720p output
.\target\release\obs-lite.exe --selftest 6 test.mp4 replay     # also saves the last 3 s as test-replay.mp4
```

It prints captured, encoded and dropped frame counts. The installer is built from a release build
with [WiX](https://wixtoolset.org/) 6.0.2 (`installer/build.ps1`).

The website in `site/` is published to GitHub Pages by `.github/workflows/pages.yml`, on each push
to `site/` and each published release; `sh site/build.sh OUT_DIR` builds it locally (it needs `gh`, to
fill in the latest release's version, sizes and hashes, and `perl`). `site/index.html` is one template
for every language and `site/i18n/<language>.json` holds its texts: each language must have every
text, or the build stops. The build writes one page per language (`/es/`, `/de/`…) with its
`hreflang` links, the FAQ as structured data, and `sitemap.xml`. The main page opens in the language chosen
before in the menu or, failing that, the first of the browser's languages the site has; search
engines, which crawl in English, see every page through the `hreflang` links. After each deploy the
workflow sends the pages in `sitemap.xml` to [IndexNow](https://www.indexnow.org/) (Bing, Yandex and
others), so those search engines recrawl them without waiting.

### How it works

```
screen (Duplication) / window (WGC) ─┐
webcam (Media Foundation) ───────────┴─► GPU canvas (region crop + webcam overlay)
                                                │
recording clock ───────────────────► video thread converts the canvas every 1/fps
                                     to NV12 (GPU shaders, or the video processor when scaling)
                                     into a queue
WASAPI desktop + mic + app ─► mixer paced by the same clock (fills silence)
                                                │
      H.264 encoder (hardware, or software) + AAC encoder ─► packets ─┬─► MP4 writer
                                                    replay buffer (in memory) ◄─┘ ─► MP4 on save
```

- `src/app.rs`: user interface (egui) and recording lifecycle.
- `src/media.rs`: recording clock, encoded packets, recording file and replay buffer.
- `src/capture.rs`, `src/camera.rs`, `src/audio.rs`: sources, preview and picture helpers, webcam
  overlay, audio inputs, noise suppression and mixer.
- `src/linux/`: the Linux side: ScreenCast portal (`portal.rs`), PipeWire capture
  (`capture.rs`), GStreamer encoding and MP4 (`encoder.rs`), audio (`audio.rs`), webcam through
  the Camera portal (`camera.rs`), hotkeys through the GlobalShortcuts portal (`hotkeys.rs`), system
  calls (`sys.rs`).
- `src/mac/`: the macOS side: ScreenCaptureKit (`sck.rs`) for screens and windows (`capture.rs`)
  and desktop audio, microphones (`audio.rs`), VideoToolbox and AudioToolbox encoding
  (`encoder.rs`), webcam (`camera.rs`), hotkeys (`hotkeys.rs`) and system calls (`sys.rs`).
- `src/win/`: the Windows side: capture sessions (`capture.rs`), display duplication
  (`duplication.rs`), canvas, frame queue and encoder
  (`encoder.rs`), Media Foundation (`mf.rs`), WASAPI (`audio.rs`), webcam (`camera.rs`), hotkeys
  (`hotkeys.rs`) and system calls (`sys.rs`).
- `src/hotkeys.rs`: hotkeys as text in the settings; registering them is platform code.
- `src/config.rs`: settings and their defaults.
- `packaging/flatpak/`: the Flatpak manifest, desktop entry and AppStream metadata.
- `build.rs`: draws the icon and embeds it in the executable.

## Privacy

Obs Lite collects no data: no telemetry, no crash reports, no analytics, no accounts. Nothing it
records is uploaded or sent anywhere. Recordings, replays and screenshots are written only to the
folder in *Settings › Output* (*Videos* by default; screenshots use the same folder), and the
settings to the file named in [Configuration](#configuration). On Windows it goes online only to GitHub, in these cases:

- **Update check**, on by default: at start-up it asks `api.github.com` for the latest release.
  *Settings › General* turns it off. *Help › Check for updates…* makes the same request when you
  choose it.
- ***Update now***, only when you click it: it downloads the new installer from
  `github.com/25Dark25/ObsLite/releases`.

Those requests carry nothing but the program's name and version (`obs-lite/<version>`); GitHub sees
your IP address like for any web page, under the
[GitHub Privacy Statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement).
Links in the app (the website, a release page) open in your browser. For no network at all on
Windows, turn the update check off, or block Obs Lite in Windows Firewall. On Linux, Obs Lite has
no network access at all.

## Security

Please report vulnerabilities privately; see [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). Each release also ships `THIRD-PARTY-LICENSES.html` with the licenses of the
crates compiled into `obs-lite.exe`, generated with [cargo-about](https://github.com/EmbarkStudios/cargo-about)
(`cargo about generate --locked --fail about.hbs -o THIRD-PARTY-LICENSES.html`).
