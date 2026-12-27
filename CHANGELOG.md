# Changelog

What changed for the people who use VDEE. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), the version numbers follow [Semantic Versioning](https://semver.org).

## [0.1.0] - 2026-12-27

The first version with this name. Before, the program was called VDRelay; if that one is still on your PC, VDEE ends it properly on the first start and takes over its settings and scenes.

VDEE is open source under the [MIT licence](LICENSE).

### Record

- The whole screen, one program or a part of the screen, up to 4K and 120 pictures a second, H.264 or H.265, wide, square or 9:16
- Computer sound and microphone, mixed or on two tracks, or only the sound of the recorded program
- Pause, countdown, markers that become chapters, drawing on the screen
- Instant replay of the last 15 seconds to 20 minutes, kept in memory or on the drive

### Studio

- Scenes with a live preview: mouse highlight, zoom, bongo cat, talking face, keys, last shortcut, mouse buttons, pictures and GIFs, texts, clock, recording time, counter, camera with green screen, video, web page
- Blurred and covered areas that stay on their place from the first picture to the last
- Backgrounds with round corners and a shadow

### Videos

- An own player and editor: split, cut, crop, speed, volume, several videos in one, saved as a new file
- Sending finished videos to a Discord webhook, as a smaller copy when they are too big. Off at first

### Under the hood

- Own code for NVIDIA's encoder and an own shader for every picture. Recording costs less than half of what it did before
- 72 unit tests, and [a page with everything else that was tested](docs/TESTS.md)

[0.1.0]: https://github.com/ChinJow/VDEE/releases/tag/v0.1.0
