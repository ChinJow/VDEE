# What was tested, and what came out

Every row links to the output of the test as it was printed. I only shortened the folder names of my PC. Rows that failed or that I could not decide are here as well, [at the end](#what-failed-and-what-is-still-open).

**The PC:** Intel Core i5-14400F (10 cores, 16 threads), NVIDIA GeForce RTX 3050 with driver 610.88, 32 GB of memory, Windows 11 26H2 (build 26300), one 1920 × 1080 screen at 60 Hz. One PC is one PC. If your numbers look different, [tell me](../CONTRIBUTING.md).

**How it was tested:** The 72 unit tests in the source run with `cargo test`. Everything below comes from a second kind of test: a copy of the program that takes its orders from a file instead of from my keyboard, a window that shows a picture I know, and scripts that open the finished video and look at the pixels and the times in it. The copy is built from the same source. "The first version" is what VDEE was before it got its own encoder code, kept to compare with.

**When:** 26 and 27 December 2026. The program was still called VDRelay in most of these runs, which is why the old name shows up in the output. Between those runs and version 0.1.0 only the name changed; the unit tests, the settings and the takeover from the old name were checked again afterwards.

Words in the raw output that need a hint: a *hole* or *gap* is a moment in which the video shows no new picture although there was one. *Steady* is the setting "Steady picture rate". *vdtest* is the test copy, *vdtest-old* the first version, *vdlab* a copy that can also run single parts.

## What it costs

Processor time is counted in cycles (`QueryProcessCycleTime`) and given in **percent of one core**. Task Manager divides by all 16 threads, so 1.6 % here is 0.10 % there. The ways are measured in turns, and ± is the standard error of the average.

**While a game runs on the same PC** (32 to 42 % of all threads busy), 1920 × 1080 at 60 pictures a second, 6 turns, [output](evidence/cost-while-a-game-runs.txt):

| | of one core | in Task Manager | memory in Task Manager | memory promised to it |
|---|--:|--:|--:|--:|
| **Recording** | **1.66 ± 0.16 %** | **0.10 %** | **6.4 MB** | 143 MB |
| Recording with a Studio scene: highlight, zoom on clicks, cat, keys | 2.05 ± 0.16 % | 0.13 % | 6.8 MB | 158 MB |
| Instant replay of the whole screen | 1.88 ± 0.11 % | 0.12 % | 7.0 MB | 147 MB |
| *First version, recording* | *4.20 ± 0.42 %* | *0.26 %* | *40.1 MB* | *111 MB* |

**On a quiet PC**, where the caches belong to VDEE alone:

| | of one core | in Task Manager | turns | Output |
|---|--:|--:|--:|---|
| Instant replay of the whole 1920 × 1080 screen | 0.99 ± 0.01 % | 0.06 % | 4 | [output](evidence/04-cost-replay.txt) |
| The same with a Studio scene | 1.09 ± 0.01 % | 0.07 % | 4 | [output](evidence/04-cost-replay.txt) |
| *The same, first version* | *2.49 ± 0.02 %* | *0.16 %* | 4 | [output](evidence/04-cost-replay.txt) |
| Recording a small window, 962 × 572 | 0.94 ± 0.01 % | 0.06 % | 6 | [output](evidence/02-03-cost-recording.txt) |
| The same with a Studio scene | 1.07 ± 0.01 % | 0.07 % | 6 | [output](evidence/02-03-cost-recording.txt) |
| The same with 15 things at once: cat, keys, texts, face, two films, a web page, blur and more | 5.23 ± 0.04 % | 0.33 % | 3 | [output](evidence/02-03-cost-everything.txt) |
| *The same small window, first version* | *2.26 ± 0.06 %* | *0.14 %* | 6 | [output](evidence/02-03-cost-recording.txt) |
| Waiting for a shortcut | 0.0009 % | 0.00 % | | [output](evidence/05-idle.txt) |

The memory promised to the program ("committed") is mostly what NVIDIA's driver reserves in its name. Today's version reserves more than the first one did, because pictures now wait on the card for each other. Eleven seconds after a replay is switched off, 0.3 MB are in use and 13 to 15 MB promised ([output](evidence/05-memory-of-replays.txt)). A settings page that is hidden behind other windows costs nothing ([output](evidence/30-hidden-page.txt)).

[`tools/cost.ps1`](../tools/cost.ps1) counts the same way and works for every program, so you can put VDEE next to what you use now. I have not measured other recorders. My PC, my settings and my program would not make a fair referee.

## Is it smooth, and is it in time

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/gaps-dark.svg">
  <img src="images/gaps-light.svg" alt="Two time lines of the same 80 seconds. The first version has 35 gaps spread over them, today's version has none.">
</picture>

| Checked | Result | Output |
|---|---|---|
| The first version and today's film the same window at the same moment for 80 s | first version: 35 holes, up to 67 ms. Today: **0** | [output](evidence/01-same-moment-old-and-new.txt) |
| The same for 40 s while a game keeps the PC busy | 47 gaps in 2,353 pictures, 46 of them 33 ms long and one 50 ms. The first version: 57, one of them 300 ms. Wherever today's version has one, the first version has one at the same moment: Windows had left those pictures out before a recorder could see them | [output](evidence/same-moment-while-a-game-runs.txt) |
| Every picture Windows hands over is in the video (12 ways to record) | at 60 and 120 a second none is missing, at 30 one at the very beginning; while scenes change up to 8 of 164 give way | [output](evidence/01-no-picture-lost.txt) |
| "Steady picture rate" with key pictures at any moment, and 15 scene changes in 3 s | 0 odd steps in 1,877 pictures at 10 to 120 a second, 0 in 652 at 4K | [1](evidence/01-steady-and-keys.txt) [2](evidence/01-steady-and-scenes.txt) [3](evidence/27-steady-and-scenes-4k.txt) |
| Replay switched on and off, recordings beside a replay, pauses | 57 files without a wrong step; with two pauses only the two steps across them differ | [output](evidence/20-steady-replay-and-pauses.txt) |
| 4K at 60 and at 120 pictures a second | 60 of 60. At 120 this card manages 109 to 114, longest gap 50 ms | [1](evidence/27-too-fast-for-the-card.txt) [2](evidence/27-beyond-the-limit.txt) |
| The whole PC stands still for 0.4 s | a small window goes on right after it, 4K at 60 a second 0.8 s after it began, both without an odd step | [output](evidence/27-after-a-standstill.txt) |
| An encoder made slow on purpose, like in a weaker card | as many new pictures as such a card can make | [output](evidence/27-a-weaker-card.txt) |
| A recorded window that changes its size three times | 8 recordings, no step longer than 16.7 ms | [output](evidence/24-window-changes-its-size.txt) |
| From the click to the first picture of the video | 0.24 to 0.38 s; 10 to 21 ms while a replay runs; 1.1 ms after a countdown | [1](evidence/20-start-of-recordings.txt) [2](evidence/20-start.txt) |
| Sound against picture | sound starts 0 to 10 ms after the first picture, 36 files | [output](evidence/20-first-sound-last-picture.txt) |
| Keys and clicks in the video against the moment they happened | 12 keys −7 to 7 ms, 8 clicks −7 to 8 ms. A picture lasts 16.7 ms | [output](evidence/07-09-delay.txt) |
| First picture of the live preview after opening the Studio page | 208 ms in the middle, 167 to 298 | [output](evidence/18-first-picture-of-the-preview.txt) |

## Do the files play

| Checked | Result | Output |
|---|---|---|
| Windows' own decoders, 14 files, H.264 and H.265, up to 3632 × 2160 | every picture of every file | [output](evidence/01-windows.txt) |
| Chromium, the same 14 files, 1,558 pictures | played to the end without an error, every picture decoded | [output](evidence/01-chromium.txt) |
| Colours of the own shader against the exact calculation | at most 1 step of 255 off | [output](evidence/01-same-picture.txt) |
| Sharpness when made smaller or larger | level with ffmpeg's bilinear and bicubic scalers | [output](evidence/27-sharp.txt) |
| A smaller copy for a webhook with a 1 MB limit, sent to a server on the same PC | 7.49 MB arrived as 0.93 MB, same length, picture and sound | [output](evidence/31-webhook.txt) |
| Markers | copied as YouTube chapters: 0:00 Start, 0:11 Marker 1, 0:22 Marker 2 | [output](evidence/22-tray-and-chapters.txt) |

## Does the Studio put things where they belong

| Checked | Result | Output |
|---|---|---|
| Mouse marks, zoom, keys, texts, GIF, face, green screen, web page, blur, 9:16, 1:1, background: 40 checks on pixels | all pass. Marks lie at most 1 pixel beside the pointer, 20 of 203,994 green pixels were left | [output](evidence/v-core.txt) |
| Zoom by shortcut, held key and click | 1× to 2× in 0.7 s and back, no jump | [output](evidence/08-zoom-kinds.txt) |
| Everything at once in one recording | 343 pictures in 5.7 s, steps 9.9 to 19.2 ms | [output](evidence/11-14-everything.txt) |

## Does what is private stay private

| Checked | Result | Output |
|---|---|---|
| Covered area while the window is moved, minimised, comes back, or the scene changes | in the right place in every picture; the covered thing is seen in none | [1](evidence/15-covered-places.txt) [2](evidence/15-every-window-picture.txt) [3](evidence/15-whole-window-covered-minimised.txt) [4](evidence/15-secret-minimised.txt) |
| First to last picture of a recording, also beside a replay | 7 recordings, no uncovered picture | [output](evidence/15-first-to-last.txt) |
| Scenes switched by shortcut while recording | what the new scene covers is gone from its first picture on | [output](evidence/16-switching-scenes.txt) |
| A word typed while it is recorded, then all files of the program searched for it | seen in the picture, found in none of 206 files | [output](evidence/30-keys-in-no-file.txt) |
| When microphone and keyboard are open | 15 situations: open only while a recording or a scene that is seen uses them | [output](evidence/30-open-only-while-used.txt) |
| The number of the countdown | on the screen, in none of the pictures of 8 recordings | [output](evidence/21-number-seen-not-filmed.txt) |

## When something goes wrong

| Checked | Result | Output |
|---|---|---|
| Damaged settings, a file saved by Notepad, a locked file, a picture of 65,000 × 65,000 | one damaged line costs that line; a locked file stays untouched and is read later; the program goes on | [1](evidence/19-files.txt) [2](evidence/19-files2.txt) |
| Other programs keep the four efficient cores busy | first picture after 196 to 368 ms, "Recording saved" after 98 to 233 ms | [output](evidence/20-start-on-a-busy-pc.txt) |
| Countdown called off | no file is left | [output](evidence/21-countdown.txt) |
| Threads after closing the settings and after a recording | all asleep | [output](evidence/18-nothing-left-running.txt) |

## What failed, and what is still open

| Checked | Result | Output |
|---|---|---|
| 4K at 240 pictures a second, which the settings do not offer | **FAIL.** One gap of 0.13 s right after the start | [output](evidence/27-beyond-the-limit.txt) |
| "Take out noise" for the microphone | **Not decided.** The filter is switched on and off again as it should be, but the only microphone of this PC is a virtual one, so I cannot hear whether it helps | [output](evidence/28-noise-filter.txt) |
| Half a percent of one core while recording, the first goal | **Not reached.** Filming a small window on a quiet PC takes 0.94 %. Of that, 0.67 % is not VDEE by my count: NVIDIA's driver 0.48, Windows' capture library about 0.2. I read that split off thread by thread while I was at it and did not keep the list, so the output only shows the sum | [output](evidence/02-03-cost-recording.txt) |

Not tested at all, because I do not have it here: AMD and Intel cards (their way through Media Foundation was only tried on the NVIDIA card), a real camera, HDR, more than one screen, laptops with two graphics cards, Windows 10. The keys and clicks in these tests were made by a script, not by fingers.
