<div align="center">

<img src="docs/images/logo.png" width="128" alt="The VDEE logo: a V and a D with an arrow in it">

# VDEE

**A screen recorder for Windows that you forget is running.**

Record your screen. Save what just happened. Add a cat that only your viewers can see.<br>
One file of 1.4 MB, written in Rust from the capture to the finished MP4.

[![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-CE422B?logo=rust&logoColor=white)](#why-rust)
[![Windows 11](https://img.shields.io/badge/Windows-11-0078D4)](#get-it)
[![One file, 1.4 MB](https://img.shields.io/badge/one_file-1.4_MB-3fb950)](https://github.com/ChinJow/VDEE/releases/latest)
[![Runtime dependencies: only windows-rs](https://img.shields.io/badge/runtime_dependencies-only_windows--rs-8957e5)](Cargo.toml)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-57606a)](LICENSE)

[**Download**](https://github.com/ChinJow/VDEE/releases/latest) ·
[Numbers](#the-numbers) ·
[Pictures](#what-it-looks-like) ·
[Features](#what-it-does) ·
[Why Rust](#why-rust) ·
[How it works](#how-it-works) ·
[Reasons not to use it](#reasons-not-to-use-it)

<br>

<img src="docs/images/game.webp" width="100%" alt="Two moving pictures side by side. Left, a small pixel game as the player sees it. Right, the recorded video of the same moment: it also shows a bongo cat, the pressed keys, a title and a counter.">

<sub>Left: the screen while VDEE records it. Right: the video. The cat, the keys, the title and the counter exist only in the file, so nothing covers the game while you play.</sub>

</div>

<br>

VDEE (say *V-dee*) sleeps in the tray until you need it. <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Z</kbd> opens a small round menu at the top of the screen: record, instant replay, microphone, your videos, settings. That's all there is to learn.

It started with a wish: the instant replay of a graphics card's overlay, but so light that it can stay on all day. The rest grew around that, and whatever runs during a recording had to pass a stopwatch before it could stay.

## The numbers

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/cost-dark.svg">
  <img src="docs/images/cost-light.svg" alt="Bar chart of processor time while a game is running, in percent of one core. Recording 1.66, instant replay 1.88, recording with a Studio scene 2.05, the first version of VDEE 4.20.">
</picture>

Recording 1080p at 60 pictures a second, with a game running next to it, takes **1.66 % of one core and 6.4 MB of memory**. Task Manager calls that 0.1 %. While it waits for a shortcut, it is 0.00 % and 0.1 MB.

Light is easy if the video is bad, so here is the rest:

| | |
|---|---|
| **Smooth** | 80 seconds side by side on a quiet PC: 35 gaps in the first version, none in today's. A heavy game [makes it harder](#reasons-not-to-use-it). |
| **In time** | Keys and clicks appear within 8 ms of the moment you made them. One picture lasts 16.7 ms. |
| **Quick** | The first picture is taken 0.24 to 0.38 s after the click. With the replay running it's 10 to 21 ms. |
| **Playable** | 14 kinds of recordings, 1,558 pictures. Windows and Chromium decode every one of them. |
| **Discreet** | A word was typed while a video showed the keys. Afterwards none of VDEE's 206 files contained it as text. |

The raw output behind these numbers is in **[docs/TESTS.md](docs/TESTS.md)**, next to the tests that failed and the ones I couldn't do. They come from one PC, an i5-14400F with an RTX 3050 on Windows 11. You don't have to believe me: [`tools/cost.ps1`](tools/cost.ps1) counts the same way for any program, so you can put VDEE next to the recorder you use now.

> **The goal I missed.** The first target was meant to be impossible: half a percent of one core. It still is. By my count, NVIDIA's driver and Windows' own capture library need 0.67 % before a recorder has done anything. In that same test, a small window on a quiet PC, all of VDEE takes 0.94 %.

## What it looks like

**The menu.** It comes out of the logo, does its job and is gone. It never shows up in a video.

<img src="docs/images/menu.png" width="100%" alt="The round menu over a game: record, replay, microphone, videos and settings around the VDEE logo">

**The Studio.** What you see in the preview is what the video gets, because both are drawn by the same lines of code. Drag things where you want them.

<img src="docs/images/studio.png" width="100%" alt="The Studio page: a live preview with a bongo cat, keys, a title and a counter, the scenes and things below it, and the settings of the cat on the right">

**Your videos.** Every recording in one window. Click one to watch it, cut it and save it as a new file.

| | |
|---|---|
| <img src="docs/images/videos.png" alt="The window with six recordings as large pictures with their length"> | <img src="docs/images/editor.png" alt="The editor: a video with a time line below it, one part chosen, buttons to split, delete, crop and add another video"> |

<details>
<summary><b>More pictures</b>: everything you can add to a video, and one of the settings pages</summary>
<br>

<img src="docs/images/add.png" width="100%" alt="The list of things that can be added to a video, next to a scene with a talking cat in front of a blurred background">
<br><br>
<img src="docs/images/settings.png" width="100%" alt="The settings page of the replay: how far back it goes, when it is on, and whether it is kept in memory or on the drive">

</details>

<sub>The games in these pictures are little drawings made for this page. The windows, the menu and the recordings are the real program.</sub>

## What it does

### Record

- The whole screen, one program, or a box you draw around something
- Up to 4K, up to 120 pictures a second, as H.264 for everywhere or H.265 for smaller files. Both limits at once is more than my RTX 3050 can do: it gets to about 110
- Wide, square, or 9:16 for Shorts and Reels, where the picture can follow your mouse
- Computer sound and your microphone, together or on two tracks, or only the sound of the recorded program
- Pause, countdown, and markers that turn into YouTube chapters
- A pen, an arrow and a box to draw on the screen while you explain something
- No coloured frame around the thing you record

### Save what just happened

Turn the replay on and VDEE keeps the last 15 seconds to 20 minutes, in memory or on the drive. <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>S</kbd> writes them to a file.

Two minutes of 1080p take up to 210 MB of memory. If you'd rather not spare that, keep the replay on the drive, and VDEE itself stays at about 5 MB. A recording and the replay of the same screen share their work, so having both on costs hardly more than one.

### Dress it up, only for the viewers

<img src="docs/images/editor.webp" width="100%" alt="Two moving pictures side by side. Left, a code editor. Right, the video of it: the mouse has a glow, the picture zooms in on a click, and the last shortcut is shown in large letters.">

Highlight the mouse, zoom in when you click, show your keys or just the last shortcut. Put a bongo cat in the corner that drums what you type, or a face that talks when you do. Add texts, GIFs, a clock, a counter, a camera with its green screen taken out, a video, or a web page such as the alert box you already use in OBS. Blur or cover what nobody should see. Keep several scenes and switch between them with a shortcut.

Your own screen stays as it is the whole time.

### Cut and share

Split, throw away the boring middle, crop, change speed and volume, join several videos. Saving copies whatever can stay as it is. After a plain cut only a few pictures are encoded again, so it's quick and the rest keeps its quality. Your original is never touched.

If you like, a finished video goes straight to a Discord channel through a webhook. Is it too big for the channel? Then VDEE sends a smaller copy and keeps the good one. This is off until you switch it on.

## Get it

1. Download **`vdee.exe`** from the [latest release](https://github.com/ChinJow/VDEE/releases/latest) and put it wherever you like.
2. Start it. There is no installer and no account, just a new icon in the tray.
3. Press <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Z</kbd>.

Windows will probably warn you, because the file isn't signed. Compare its SHA-256 with the one in the release notes, or [build it yourself](#build-it-yourself).

**You need** Windows 11 and a graphics card that can encode video. NVIDIA cards with a driver from 2021 or later are what VDEE is made for and tested on. AMD and Intel cards take a second way through Windows' Media Foundation, which I could only try on my NVIDIA card. Windows 10 from version 2004 on might work; nobody has tried. If you have such a PC, [your report](https://github.com/ChinJow/VDEE/issues/new/choose) would help a lot.

**To get rid of it,** switch off *Start with Windows*, exit it from the tray, then delete the file and the folder `%APPDATA%\VDEE`.

### Shortcuts

All of them begin with <kbd>Ctrl</kbd> + <kbd>Alt</kbd>, and all of them can be changed.

| Key | Does |
|:-:|---|
| <kbd>Z</kbd> | Open the menu |
| <kbd>X</kbd> | Start a recording, and save it |
| <kbd>S</kbd> | Save the replay |
| <kbd>D</kbd> | Replay on, off |
| <kbd>V</kbd> | Microphone on, off |
| <kbd>P</kbd> | Pause, go on |
| <kbd>B</kbd> | Set a marker |
| <kbd>W</kbd> | Draw on the screen |
| <kbd>A</kbd> | Zoom in on the mouse |
| <kbd>N</kbd> | Next scene |
| <kbd>C</kbd> | Count one more |

The last six belong to VDEE only while you record, and only if there is something for them to do. The rest of the time other programs can have those keys.

## Why Rust

A recorder is a guest on your PC. It runs for hours next to something that matters more, and it must not stutter, grow or fall over. That is the kind of program Rust was made for, and I'm proud of how much of VDEE is simply Rust: the calls to the card's encoder and decoder, the MP4 reader and writer, the player, the editor, the cat and every button live in this repository.

**Nobody stops to clean up.** At 60 pictures a second there are 16.7 ms for each. Rust has no garbage collector that could pick a bad one.

**What was borrowed goes back.** Each texture, window, microphone and encoder has an owner in the code, and when the last owner is gone, so is the thing behind it. Eleven seconds after you switch off a replay, VDEE is back at 0.3 MB.

**Threads can't step on each other.** Picture, sound and files each have a thread of their own. If two of them touched the same data without a lock, it wouldn't be a bug to hunt at night. It wouldn't compile. Only seven types around Windows objects are vouched for by hand.

**`unsafe` stays at the edge.** Talking to Windows and to NVIDIA's driver needs it, so the word is on 416 of 26,337 lines. The parts that do the thinking have none: [`clip.rs`](src/clip.rs) reads MP4 files, [`mp4.rs`](src/mp4.rs) writes them, [`ring.rs`](src/ring.rs) holds the replay, [`studio.rs`](src/studio.rs) the scenes. Open a broken video and you get a message instead of a crash.

**One dependency at run time,** Microsoft's own [`windows-rs`](https://github.com/microsoft/windows-rs). No Electron, no .NET, no FFmpeg, no Qt. What comes out is one file you can carry around.

And it lets tests read like promises. These are four of the 72:

```text
test mp4::tests::a_failed_write_leaves_what_was_there_playable ... ok
test show::tests::what_is_covered_stays_covered_wherever_it_is_by_now ... ok
test count::tests::nobody_can_film_the_number_when_the_recorder_starts ... ok
test settings::tests::the_secret_stays_hidden ... ok
```

## How it works

```mermaid
flowchart LR
    subgraph card["On the graphics card"]
        direction LR
        screen["Screen or<br/>program"] --> stage["One shader:<br/>size, zoom, cat,<br/>keys, blur"] --> encoder["The card's<br/>own encoder"]
    end
    sound["Computer sound<br/>and microphone"]
    encoder --> ring[("Replay")]
    encoder --> mp4["MP4 file"]
    sound --> ring
    sound --> mp4
    ring -->|"Ctrl + Alt + S"| mp4
    mp4 ~~~ room[" "]
    style room fill:none,stroke:none
```

Four ideas do most of the work:

- **The picture never leaves the graphics card.** Windows hands it over there, one shader puts everything on it, and the card's own encoder compresses it. The processor only sees the small finished packets.
- **Wake up less often.** Four pictures wait on the card and are fetched in one go.
- **Do nothing twice, and nothing for nobody.** While the screen stands still, one picture every two seconds is enough. While no scene shows your keys, nobody listens to the keyboard.
- **Expect the plug to be pulled.** While recording, the MP4 is written in pieces of two seconds that already play. A crash costs you the last piece, not the evening.

| File | What it does |
|---|---|
| [`video.rs`](src/video.rs) | Gets the pictures from Windows and keeps them in time |
| [`stage.rs`](src/stage.rs), [`stage.hlsl`](src/stage.hlsl) | Draw a picture of the video, straight into the format the encoder reads |
| [`nvenc.rs`](src/nvenc.rs) | Talks to NVIDIA's encoder directly |
| [`audio.rs`](src/audio.rs) | Mixes sounds whose clocks all run a little wrong |
| [`engine.rs`](src/engine.rs), [`ring.rs`](src/ring.rs), [`mp4.rs`](src/mp4.rs) | Recordings, the replay, the files |
| [`show.rs`](src/show.rs), [`props.rs`](src/props.rs), [`toys.rs`](src/toys.rs) | What lies on the video, where, and what it looks like |
| [`play.rs`](src/play.rs), [`edit.rs`](src/edit.rs), [`clip.rs`](src/clip.rs) | The player, the cutter, the MP4 reader |
| [`settings.rs`](src/settings.rs), [`videos.rs`](src/videos.rs), [`menu.rs`](src/menu.rs) | The windows, drawn with Direct2D |

Every file begins with a few sentences on what it is for and why it is the way it is. They are written to be read.

## Build it yourself

You need [Rust](https://rustup.rs) 1.94 or newer and the *Desktop development with C++* part of the [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/).

```powershell
git clone https://github.com/ChinJow/VDEE
cd VDEE
cargo build --release    # target\release\vdee.exe
cargo test               # 72 tests
```

## Reasons not to use it

- **You stream live.** VDEE only makes files. [OBS Studio](https://obsproject.com) is the right tool for that, and a very good one.
- **You need plugins, capture cards or a studio full of cameras.** OBS again.
- **You are not on Windows.** VDEE leans on Windows in every corner.
- **You have an AMD or Intel card and something you can film only once.** Try VDEE on something unimportant first.
- **You need every single picture of a heavy game.** When the graphics card is busy, Windows leaves out a picture now and then before VDEE gets to see it. With a game running I counted 47 gaps in 2,353 pictures, nearly all of them one picture long.
- **You want something that has proven itself for years.** This is version 0.1.0, tested hard, but on a single PC without a real camera, HDR or a second screen.

## Privacy

There is no account, no telemetry and no update check. One file in the source can open a connection, [`share.rs`](src/share.rs), and it does so when you have switched on the webhook. A web page you put into a scene comes from the internet too, of course.

The address of your webhook works like a password, so it never appears in a message or in a log. The keyboard is only listened to while a scene shows what you press, and nothing of it is written down. The microphone is open while something uses it, and closed again afterwards. [How this was tested](docs/TESTS.md#does-what-is-private-stay-private).

## Taking part

The best thing you can bring is a PC that isn't mine. [CONTRIBUTING.md](CONTRIBUTING.md) says how, [SECURITY.md](SECURITY.md) is for holes that shouldn't be public yet, and [CHANGELOG.md](CHANGELOG.md) for what is new.

**Licence.** [MIT](LICENSE). Use it, change it, build something new from it; only the notice has to stay. The program also contains Microsoft's `windows-rs` and Rust's standard library, and [here are their notices](docs/THIRD-PARTY.md).

VDEE is an independent project. It has nothing to do with NVIDIA, Microsoft, OBS, Discord or YouTube, whose names belong to them. Bongo cats go back to a drawing by StrayRogue that DitzyFlama gave its bongos. The one in here was drawn for VDEE.
